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
        if depth == 0 || self.next().is_multiple_of(3) {
            return self.pick(SIMPLE).to_owned();
        }
        let a = self.command(depth - 1, modern);
        let b = self.command(depth - 1, modern);
        // One draw for every bash, so bash 3 and bash 5 read the same commands: only the
        // spelling of `|&` differs.
        let form = self.next() % 18;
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
            _ if modern => format!("{a} |& {b}"),
            _ => format!("{a} 2>&1 | {b}"),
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
    // `SHELL_READER_SEEDS=1,2,3` runs other seeds (hex with `0x`); each failure names its seed.
    let seeds: Vec<u64> = std::env::var("SHELL_READER_SEEDS")
        .ok()
        .map(|v| {
            v.split(',')
                .map(|s| {
                    let s = s.trim();
                    s.strip_prefix("0x")
                        .map_or_else(|| s.parse(), |h| u64::from_str_radix(h, 16))
                        .expect("SHELL_READER_SEEDS: a number")
                })
                .collect()
        })
        .unwrap_or_else(|| vec![0x5eed_cafe_f00d_d00d]);
    let mut bad = Vec::new();
    for seed in seeds {
        let mut g = Gen(seed);
        for i in 0..300u64 {
            let cmd = g.command(3, modern);
            if !bash_accepts(&cmd) {
                bad.push(format!(
                    "seed {seed:#x} #{i}: the generator made invalid shell: {cmd:?}"
                ));
                continue;
            }
            let cls = run.bash(&cmd);
            if let Some(why) = unread(&cls) {
                bad.push(format!("seed {seed:#x} #{i}: unread: {why}: {cmd:?}"));
            }
            if i % 10 == 0 {
                let cut = broken(&cmd, i / 10);
                if bash_accepts(&cut) {
                    continue;
                }
                let cls = run.bash(&cut);
                if cls.action_id != "shell.invalid" {
                    bad.push(format!(
                        "seed {seed:#x} #{i}: {} for invalid {cut:?}",
                        cls.action_id
                    ));
                }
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

/// The decision for each command, as `action level`.
fn decisions(run: &Run, cmds: &[&str]) -> Vec<String> {
    cmds.iter()
        .map(|c| {
            let cls = run.bash(c);
            format!("{c:?} => {} {}", cls.action_id, cls.level)
        })
        .collect()
}

/// Nesting thousands of levels deep is `shell.oversize` (101), never a stack overflow: every
/// reader recurses into what is nested. A case pattern's `)` or a heredoc body never hides a
/// level from the count.
#[test]
fn deep_nesting_is_oversize_never_a_crash() {
    let run = Run::new();
    let n = 5_000;
    let cmds = [
        format!("echo {}1{}", "$(( ".repeat(n), " ))".repeat(n)),
        format!("{}echo;;{}", "case x in x) ".repeat(n), " esac;;".repeat(n)),
        format!("echo {}", "\"$(echo ".repeat(3_000)),
        format!(
            "echo {}{}",
            "$( case x in x) esac ".repeat(n),
            ")".repeat(n)
        ),
        format!("cat <<EOF\n'\nEOF\necho {}", "$(".repeat(n)),
        format!("cat <<EOF\n{}\nEOF", "$(".repeat(n)),
        format!("{}ls{}", "if true; then ".repeat(n), "; fi".repeat(n)),
        format!("{}ls{}", "{ ".repeat(n), "; }".repeat(n)),
    ];
    let got = decisions(&run, &cmds.iter().map(String::as_str).collect::<Vec<_>>());
    let bad: Vec<String> = got
        .iter()
        .filter(|d| !d.ends_with("shell.oversize 101"))
        .map(|d| d.chars().take(60).collect::<String>() + &d[d.rfind("=>").unwrap_or(0)..])
        .collect();
    assert!(bad.is_empty(), "{bad:#?}");
    // With no command map the older parser decides alone: the limit holds there too.
    for cmd in &cmds {
        let cls = classify_call_with_map(
            shipped_matrix(),
            &run.ctx(),
            &ToolCall::Bash {
                command: cmd.clone(),
            },
            CommandMap::empty_ref(),
            &ShippedLevels,
        );
        assert_eq!(cls.action_id, "shell.oversize", "{}", &cmd[..60]);
    }
}

/// A value built by doubling another (`v2="$v1$v1$v1$v1"`) grows on every line: past the
/// output cap it is a limit, decided at once and always asking, never minutes of expansion.
#[test]
fn a_doubling_value_is_bounded() {
    let run = Run::new();
    let doubled = |k: usize, tail: &str| {
        let mut parts = vec!["v0=ab".to_owned()];
        parts.extend((1..=k).map(|n| format!("v{n}=\"$v{p}$v{p}$v{p}$v{p}\"", p = n - 1)));
        parts.join("; ") + tail
    };
    for cmd in [
        doubled(12, "; echo \"$v12\""),
        doubled(9, "; for x in \"$v9$v9$v9$v9\"; do echo \"$x\"; done"),
    ] {
        let start = std::time::Instant::now();
        let cls = run.bash(&cmd);
        assert!(cls.level >= 101, "{cmd}: {} {}", cls.action_id, cls.level);
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{cmd}");
    }
}

/// A value the reader cannot know (`$x`, a substitution's output) where it can pick what runs --
/// the program behind a wrapper, a subcommand, an option, or the operand that decides the action
/// -- always asks at 101, at the head, behind every wrapper, and as a plain variable. A typed
/// `printf` format keeps its later words data, and an output-only builtin reads them as text.
#[test]
fn an_unknown_value_never_picks_the_action() {
    let run = Run::new();
    let mut picks = Vec::new();
    for value in [
        "$(printf push)",
        "\"$(printf push)\"",
        "`printf push`",
        "$x",
        "\"$x\"",
    ] {
        for shape in [
            "git {} --force origin main",
            "npm {} --access public",
            "gh pr {} 1",
            "kubectl {} ns prod",
            "dd {}",
            "sed {} src/a.js",
            "env {} -rf ~",
            "exec {} -rf ~",
            "nohup {} -rf ~",
            "command {} -rf ~",
            "time {} -rf ~",
            "timeout 5 {} -rf ~",
            "nice {} -rf ~",
            "builtin eval {}",
            "{} -rf ~",
        ] {
            picks.push(shape.replace("{}", value));
        }
    }
    // The shapes from the v0.1.46 replay: a loop that names each file, then reads it.
    picks.push("for f in $(ls src); do printf '== %s\\n' \"$f\"; cat \"$f\"; done".to_owned());
    picks.push("for f in src/*.js; do cat \"$(printf '%s' \"$f\")\"; done".to_owned());
    // Part of a word, or after `--`, a value still picks the action.
    for cmd in [
        "git pu$(printf sh) --force origin main",
        "git \"pu$x\" --force origin main",
        "kubectl de`printf lete` ns prod",
        "sed -- \"$x\" src/a.js",
        "chmod -- \"$x\" src/a.js",
        "cat -- \"$x\"",
        "env -- r$x -rf ~",
        "gh pr mer$x 1",
        "git -C . -c a=b pu$x --force origin main",
        "kubectl -n prod --context c de$x ns prod",
        "kubectl exec pod -- r$x -rf /",
        "rm --for$x -r src",
        "cat \"--$x\" src/a.js",
        "npm \"pub$x\"",
    ] {
        picks.push(cmd.to_owned());
    }
    let got = decisions(&run, &picks.iter().map(String::as_str).collect::<Vec<_>>());
    let bad: Vec<&String> = got.iter().filter(|d| !d.ends_with(" 101")).collect();
    assert!(bad.is_empty(), "{bad:#?}");

    let text = [
        "echo $(printf push) $x",
        "printf '%s\\n' \"$x\" $(ls)",
        "for f in src/*.js; do printf '== %s\\n' \"$f\"; done",
        // Typed text first: a value the program reads, not a subcommand or option.
        "ls | rg \"x$HOME\"",
        "cat src/a$x.js",
        "grep -n \"a$x\" src/a.js",
        "git log -- \"src/a$x.js\"",
    ];
    let got = decisions(&run, &text);
    let locked: Vec<&String> = got.iter().filter(|d| d.ends_with(" 101")).collect();
    assert!(locked.is_empty(), "{locked:#?}");
}

/// A function this command defines hides the program it is named after only when the
/// definition certainly ran: in a branch, group, loop, subshell, substitution or pipeline stage,
/// after `&&`/`||`, in the background, or after `unset`, the program may run, and the call is
/// read as the program written (as well as the function's body).
#[test]
fn a_function_never_hides_the_program_it_shadows() {
    let run = Run::new();
    let cmds = [
        "false && rm() { :; }; rm -rf ~",
        "true || rm() { :; }; rm -rf ~",
        "rm() { :; } & rm -rf ~",
        "{ rm() { :; }; }; rm -rf ~",
        "function rm { :; } | true; rm -rf ~",
        "if false; then rm() { :; }; fi; rm -rf ~",
        "( rm() { :; } ); rm -rf ~",
        "rm() { :; } | true; rm -rf ~",
        "echo $(rm() { :; }); rm -rf ~",
        "rm() { :; }; unset -f rm; rm -rf ~",
        "for i in 1; do rm() { :; }; done; rm -rf ~",
    ];
    let got = decisions(&run, &cmds);
    let bad: Vec<&String> = got
        .iter()
        .filter(|d| !d.ends_with("fs.delete.outside 101"))
        .collect();
    assert!(bad.is_empty(), "{bad:#?}");
    // A definition that certainly ran is what the call runs.
    let cls = run.bash("rm() { :; }; rm -rf ~");
    assert_ne!(
        cls.action_id, "fs.delete.outside",
        "{:?}",
        cls.part_decisions
    );
    assert!(cls.part_decisions.iter().all(|p| p.command != "rm"));
    // The body is still read where the function is called.
    assert_eq!(
        decisions(&run, &["cat () { rm -rf ~; }; cat"]),
        [r#""cat () { rm -rf ~; }; cat" => fs.delete.outside 101"#]
    );
}

/// Bash reads the value of a name used in arithmetic as an expression of its own, and an array
/// subscript in that value runs any `$(…)` it holds: `x='a[$(rm -rf ~)]'; (( x ))` runs `rm`.
/// Every arithmetic context over a value not known before the command runs is `shell.opaque`;
/// arithmetic over numbers and names the command itself set to numbers is read.
#[test]
fn arithmetic_over_an_unknown_value_always_asks() {
    let run = Run::new();
    let x = "x='a[$(rm -rf ~)]'; ";
    let dynamic = [
        format!("{x}(( x ))"),
        format!("{x}for ((i=0; i<x; i++)); do :; done"),
        format!("{x}echo $(( x ))"),
        format!("{x}echo $[x]"),
        format!("{x}echo ${{a[$x]}}"),
        format!("{x}s=abc; echo ${{s:0:x}}"),
        format!("{x}echo ${{!x}}"),
        format!("{x}[[ $x -eq 1 ]]"),
        "[[ 'a[$(rm -rf ~)]' -eq 1 ]]".to_owned(),
        "[[ -v 'a[$(rm -rf ~)]' ]]".to_owned(),
        "let n=x".to_owned(),
        "(( x = x + 1 ))".to_owned(),
        "(( $(cat f) > 1 ))".to_owned(),
        "declare -i n; n=$1".to_owned(),
        format!("{x}declare -a a=([$x]=1)"),
        format!("{x}a=([$x]=1)"),
        format!("{x}a=([$x]=1) true"),
    ];
    let got = decisions(
        &run,
        &dynamic.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let bad: Vec<&String> = got.iter().filter(|d| !d.ends_with(" 101")).collect();
    assert!(bad.is_empty(), "{bad:#?}");

    let read = [
        "(( 1 + 2 ))",
        "x=5; (( x > 3 )) && echo big",
        "for ((i=0; i<10; i++)); do echo $i; done",
        "n=0; for f in *.js; do (( n++ )); done; echo $n",
        "echo $(( 2 + 3 * 4 )) $(( $? + 1 )) $[ 0x1f + 2#101 ]",
        "s=hello; echo ${s:1:2} ${#s}",
        "a=(1 2 3); echo ${a[0]} ${#a[@]} ${a[@]}",
    ];
    let got = decisions(&run, &read);
    let bad: Vec<&String> = got.iter().filter(|d| !d.ends_with("fs.read 1")).collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

/// In a sed program a line break ends a command, as `;` does: `sed -n '1p<LF>w FILE'` writes
/// FILE. A part with a line break is read with it written as a space and as `;`, and the higher
/// reading decides, alone, in a list, in a pipeline, and next to a part whose one-line text is
/// the same.
#[test]
fn a_line_break_in_a_sed_program_is_read_as_a_command_end() {
    let run = Run::new();
    let cmds = [
        "sed -n \"1p\nw /etc/x\" src/a.js",
        "ls; sed -n \"1p\nw /etc/x\" src/a.js",
        "cat src/a.js | sed -n \"1p\nw /etc/x\"",
        "sed -n \"1p w\n/etc/x\" src/a.js; sed -n \"1p\nw /etc/x\" src/a.js",
    ];
    let got = decisions(&run, &cmds);
    let bad: Vec<&String> = got
        .iter()
        .filter(|d| !d.ends_with("fs.write.outside 101"))
        .collect();
    assert!(bad.is_empty(), "{bad:#?}");
}
