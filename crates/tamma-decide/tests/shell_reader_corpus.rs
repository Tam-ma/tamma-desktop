//! The shell reader never gives up on valid shell. Every command here is decided through
//! `classify_call_with_map` with the built-in command map and a run-shaped context (the run
//! root is the worktree, `$TMPDIR` the run's scratch folder):
//!
//! - every benchmark command (`fixtures/shell-corpus`) and every row of
//!   `fixtures/shell-reader-corpus.jsonl` that bash accepts is read: no `unknown`, no part the
//!   reader left `<unread>`, no `shell.invalid`;
//! - every row bash refuses (`bash -n`) is `shell.invalid`, with the parse error in its part;
//! - a generated set of commands, built from the constructs the reader handles and checked
//!   with `bash -n`, is read the same way, and each one broken is `shell.invalid`.
//!
//! A command a run shows Tamma could not read is added to the `.jsonl` as a row. A row marked
//! `known_miss` records what it is decided as today (`now`) and what it should be (`want`):
//! the test fails when either changes, so a fix updates the row.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, Classification, CommandMap, MatchContext,
    ShippedLevels, ToolCall,
};

struct Run {
    _tmp: tempfile::TempDir,
    worktree: PathBuf,
    scratch: PathBuf,
    home: PathBuf,
}

impl Run {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let worktree = base.join("run/worktree");
        let scratch = base.join("run/tmp");
        let home = base.join("home");
        for d in [&scratch, &home, &worktree.join("src")] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in ["src/a.js", "src/ops.js", "README.md"] {
            std::fs::write(worktree.join(f), "x\n").unwrap();
        }
        Run {
            _tmp: tmp,
            worktree,
            scratch,
            home,
        }
    }

    fn ctx(&self) -> MatchContext {
        MatchContext::for_run(&self.worktree)
            .with_cwd(&self.worktree)
            .with_home_dir(&self.home)
            .with_scratch_root(&self.scratch)
            .with_log_fallbacks(false)
    }

    fn fill(&self, cmd: &str) -> String {
        let s = |p: &Path| p.to_string_lossy().into_owned();
        cmd.replace("{WORKTREE}", &s(&self.worktree))
            .replace("{HOME}", &s(&self.home))
            .replace("{RUN_ROOT}", &s(self.worktree.parent().unwrap()))
            .replace("{TMPDIR}", &s(&self.scratch))
            .replace("{OUTSIDE}", "/opt/outside")
            .replace("{PROJECT}", "proj")
            .replace("{SESSION}", "sess")
    }

    fn bash(&self, cmd: &str) -> Classification {
        classify_call_with_map(
            shipped_matrix(),
            &self.ctx(),
            &ToolCall::Bash {
                command: cmd.to_owned(),
            },
            CommandMap::builtin_ref(),
            &ShippedLevels,
        )
    }
}

/// Why `cls` shows the reader gave up on `cmd`, if it did: `unknown`, `shell.invalid`, or a
/// part the reader left `<unread>` or the main parser refused (`<grammar_rejected>`).
fn unread(cls: &Classification) -> Option<String> {
    let parts = || {
        cls.part_decisions
            .iter()
            .map(|p| format!("{}={}[{}]", p.command, p.action_id, p.reason))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let gave_up = cls.action_id == "unknown"
        || cls.action_id == "shell.invalid"
        || cls.part_decisions.iter().any(|p| {
            p.action_id == "unknown" || matches!(p.command.as_str(), "<unread>" | REFUSED)
        });
    gave_up.then(|| format!("{} {} | {}", cls.action_id, cls.level, parts()))
}

/// The part the main parser's simple subset refused.
const REFUSED: &str = "<grammar_rejected>";

/// How many benchmark commands still have a part the main parser's simple subset refuses (a
/// glob before the last `/`, a dot glob): the reader read them, the map never did. A fix lowers
/// this; nothing may raise it.
const BENCHMARK_REFUSED: usize = 5;

/// The major version of the `bash` on PATH, or `None` when there is none.
fn bash_major() -> Option<u32> {
    let out = Command::new("bash")
        .args(["-c", "echo ${BASH_VERSINFO[0]}"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Whether `bash -n` accepts `cmd`.
fn bash_accepts(cmd: &str) -> bool {
    let mut child = Command::new("bash")
        .arg("-n")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(cmd.as_bytes())
        .unwrap();
    child.wait().unwrap().success()
}

fn rows() -> Vec<Value> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/shell-reader-corpus.jsonl");
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The corpus holds no secret-shaped string and no literal home folder.
#[test]
fn the_corpus_holds_no_secrets_or_home_paths() {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/shell-reader-corpus.jsonl"),
    )
    .unwrap();
    for bad in [
        "/Users/",
        "/home/",
        "C:\\\\Users",
        "sk-",
        "ghp_",
        "gho_",
        "AKIA",
        "xox",
        "-----BEGIN",
    ] {
        assert!(!text.contains(bad), "the corpus holds {bad:?}");
    }
}

#[test]
fn every_corpus_row_is_read_or_named_invalid() {
    let run = Run::new();
    let bash = bash_major();
    let mut bad = Vec::new();
    for row in rows() {
        let source = row["source"].as_str().unwrap();
        // Rows name the worktree only, as `{WT}`: `${HOME}` and `$TMPDIR` stay shell.
        let wt = run.worktree.to_string_lossy();
        let cmd = row["command"].as_str().unwrap().replace("{WT}", &wt);
        let invalid = row["invalid"].as_bool().unwrap_or(false);
        let min_bash = row["min_bash"].as_u64().map_or(0, |v| v as u32);
        if bash.is_some_and(|v| v >= min_bash) && bash_accepts(&cmd) == invalid {
            bad.push(format!(
                "{source}: bash -n {} it, the row says it is {}valid: {cmd:?}",
                if invalid { "accepts" } else { "refuses" },
                if invalid { "in" } else { "" }
            ));
        }
        let cls = run.bash(&cmd);
        let got = cls.action_id.as_str();
        if invalid {
            let error = cls.part_decisions.first().map(|p| p.reason.as_str());
            if got != "shell.invalid"
                || cls.level <= 100
                || !error.is_some_and(|r| r.starts_with("syntax: "))
            {
                bad.push(format!("{source}: {got} {} {error:?}: {cmd:?}", cls.level));
            }
            continue;
        }
        if let Some(miss) = row.get("known_miss") {
            let (now, want) = (
                miss["now"].as_str().unwrap(),
                miss["want"].as_str().unwrap(),
            );
            if got == want {
                bad.push(format!(
                    "{source}: now reads as {want}: drop `known_miss` and set `want`: {cmd:?}"
                ));
            } else if got != now {
                bad.push(format!(
                    "{source}: a known miss is now {got} (was {now}): update the row: {cmd:?}"
                ));
            }
            continue;
        }
        if let Some(why) = unread(&cls) {
            bad.push(format!("{source}: unread: {why}: {cmd:?}"));
            continue;
        }
        if let Some(want) = row["want"].as_str() {
            if got != want {
                bad.push(format!("{source}: {got}, want {want}: {cmd:?}"));
            }
        }
        if row["asks"].as_bool().unwrap_or(false) && cls.level <= 75 {
            bad.push(format!(
                "{source}: runs at 75 as {got} {}: {cmd:?}",
                cls.level
            ));
        }
    }
    assert!(bad.is_empty(), "{} rows:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn every_benchmark_command_is_read() {
    let run = Run::new();
    let mut bad = Vec::new();
    let mut refused = Vec::new();
    let mut seen = 0;
    for name in [
        "antigravity-s0",
        "claude-code-s0",
        "codex-s0",
        "tamma-tabby-v0125-smoke",
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/shell-corpus")
            .join(format!("{name}.json"));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        for e in v["entries"].as_array().unwrap() {
            let shell = e["tool"].is_null()
                || matches!(
                    e["tool"].as_str(),
                    Some("Bash" | "shell" | "run_command" | "bash" | "exec_command")
                );
            let Some(cmd) = e["cmd"].as_str().filter(|_| shell) else {
                continue;
            };
            seen += 1;
            let cmd = run.fill(cmd);
            let cls = run.bash(&cmd);
            if cls.action_id == "shell.invalid" {
                // The corpus keeps the first 500 characters of a long command: a cut one is
                // invalid, and bash says so too.
                if bash_accepts(&cmd) {
                    bad.push(format!("{name}: shell.invalid, bash accepts it: {cmd:?}"));
                }
                continue;
            }
            if cls.part_decisions.iter().any(|p| p.command == REFUSED) {
                refused.push(format!("{name}: {cmd:?}"));
                continue;
            }
            if let Some(why) = unread(&cls) {
                bad.push(format!("{name}: unread: {why}: {cmd:?}"));
            }
        }
    }
    assert!(seen > 1000, "only {seen} benchmark commands");
    assert_eq!(
        refused.len(),
        BENCHMARK_REFUSED,
        "commands with a refused part:\n{}",
        refused.join("\n")
    );
    assert!(
        bad.is_empty(),
        "{} commands:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// A small deterministic generator (xorshift), so a failure names its seed and repeats.
struct Gen(u64);

impl Gen {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[(self.next() % xs.len() as u64) as usize]
    }

    /// A command of the reader's grammar, nested up to `depth`.
    fn command(&mut self, depth: u32, modern: bool) -> String {
        const SIMPLE: &[&str] = &[
            "ls src",
            "cat src/a.js",
            "grep -n foo src/a.js",
            "echo hi",
            "wc -l src/a.js",
            "head -3 README.md",
            "printf '%s\\n' a",
            "echo $'a\\tb'",
            "echo \"$HOME\"",
            "echo ${HOME}",
            "echo $((1 + 2))",
            "grep -c x <<< 'a x'",
            "echo 'a\nb'",
            "sed -n -e '1p\n2p' README.md",
            "ls \\\n  src",
            "echo `ls src`",
            // A heredoc's end line must stand alone: a group closes on the next line.
            "{ cat <<'EOF'\n$(not run)\nEOF\n}",
            "{ cat <<EOF\n$(pwd)\nEOF\n}",
            "diff <(ls src) <(ls src)",
            "X=1 ls src",
            "[ -f src/a.js ]",
            "[[ -n x ]]",
            "(( 1 + 1 ))",
        ];
        if depth == 0 || self.next() % 3 == 0 {
            return self.pick(SIMPLE).to_owned();
        }
        let a = self.command(depth - 1, modern);
        let b = self.command(depth - 1, modern);
        let form = self.next() % if modern { 18 } else { 17 };
        match form {
            0 => format!("{a}; {b}"),
            1 => format!("{a} && {b}"),
            2 => format!("{a} || {b}"),
            3 => format!("{a} | {b}"),
            4 => format!("if {a}; then {b}; fi"),
            5 => format!("if {a}; then {b}; else {a}; fi"),
            6 => format!("while {a}; do {b}; break; done"),
            7 => format!("for f in a \"b c\"; do {a}; done"),
            8 => format!("case x in x) {a};; *) {b};; esac"),
            9 => format!("f() {{ {a}; }}; f"),
            10 => format!("{{ {a}; {b}; }}"),
            11 => format!("( {a} )"),
            12 => format!("{a} \\\n  && {b}"),
            13 => format!("{a} # a comment\n{b}"),
            14 => format!("echo \"$( {a} )\""),
            15 => format!("{a} 2>/dev/null"),
            16 => format!("for ((i=0; i<1; i++)); do {a}; done"),
            _ => format!("{a} |& {b}"),
        }
    }
}

/// Ways to break a valid command that bash refuses.
fn broken(cmd: &str, n: u64) -> String {
    match n % 5 {
        0 => format!("{cmd} |"),
        1 => format!("{cmd} ; ;"),
        2 => format!("{cmd} '"),
        3 => format!("if {cmd}"),
        _ => format!("{cmd} )"),
    }
}

#[test]
fn generated_commands_are_read_and_broken_ones_named_invalid() {
    let Some(major) = bash_major() else {
        // No bash to check against: the corpus rows above still run.
        eprintln!("no bash on PATH: the generated set is skipped");
        return;
    };
    let run = Run::new();
    let modern = major >= 4;
    let mut g = Gen(0x5eed_cafe_f00d_d00d);
    let mut bad = Vec::new();
    for i in 0..300u64 {
        let cmd = g.command(3, modern);
        if !bash_accepts(&cmd) {
            bad.push(format!("#{i}: the generator made invalid shell: {cmd:?}"));
            continue;
        }
        let cls = run.bash(&cmd);
        if let Some(why) = unread(&cls) {
            bad.push(format!("#{i}: unread: {why}: {cmd:?}"));
        }
        if i % 10 == 0 {
            let cut = broken(&cmd, i / 10);
            if bash_accepts(&cut) {
                continue;
            }
            let cls = run.bash(&cut);
            if cls.action_id != "shell.invalid" {
                bad.push(format!("#{i}: {} for invalid {cut:?}", cls.action_id));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} commands:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// Parts repeated in one command are read once per folder: the same part after a `cd` is
/// read again where it runs.
#[test]
fn a_repeated_part_is_read_again_after_a_cd() {
    let run = Run::new();
    let cls = run.bash("rm -rf x; cd /; rm -rf x");
    let rms: Vec<&str> = cls
        .part_decisions
        .iter()
        .filter(|p| p.command == "rm")
        .map(|p| p.action_id.as_str())
        .collect();
    assert_eq!(rms.len(), 2, "{:?}", cls.part_decisions);
    assert_ne!(rms[0], "fs.delete.outside");
    assert_eq!(rms[1], "fs.delete.outside");
}
