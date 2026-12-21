//! #320's shell corpus (1,182 commands) replayed through the whole policy at dial 75: #315's
//! floor first, then the command map (#353). The matcher-level replay is `tamma-decide`'s
//! `dial75_corpus`.
//!
//! The full replay takes minutes (each loopback command looks up the run's ports), so it is
//! `#[ignore]`d: `cargo test -p tamma-providers --test dial75_policy_replay -- --ignored`. Set
//! `TAMMA_REPLAY_OUT` to a file path to write one line per command (both layers' decisions)
//! for a before/after diff. The tabby run and the governance check over every row run in CI.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::json;
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, CommandMap, InheritedEnv, MatchContext, ShippedLevels,
    ToolCall,
};
use tamma_providers::approvals::{is_governance_command, ReadPolicy};
use tamma_providers::driver::ApprovalRequest;

const FIXTURES: &[&str] = &[
    "antigravity-s0",
    "claude-code-s0",
    "codex-s0",
    "tamma-tabby-v0125-smoke",
];

fn corpus(name: &str) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tamma-decide/tests/fixtures/shell-corpus")
        .join(format!("{name}.json"));
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["tool"].is_null()
                || matches!(
                    e["tool"].as_str(),
                    Some("Bash" | "shell" | "run_command" | "bash" | "exec_command")
                )
        })
        .filter_map(|e| e["cmd"].as_str().map(str::to_owned))
        .collect()
}

struct Run {
    _tmp: tempfile::TempDir,
    worktree: PathBuf,
    scratch: PathBuf,
    home: PathBuf,
}

impl Run {
    fn fill(&self, cmd: &str) -> String {
        cmd.replace("{WORKTREE}", &self.worktree.to_string_lossy())
            .replace("{HOME}", &self.home.to_string_lossy())
            .replace(
                "{RUN_ROOT}",
                &self.worktree.parent().unwrap().to_string_lossy(),
            )
            .replace("{TMPDIR}", &self.scratch.to_string_lossy())
            .replace("{OUTSIDE}", "/opt/outside")
            .replace("{PROJECT}", "proj")
            .replace("{SESSION}", "sess")
    }
}

/// A git checkout holding every relative file a command names, like `dial75_corpus`'s.
fn run_for(cmds: &[String]) -> Run {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let worktree = base.join("run/worktree");
    let scratch = base.join("run/tmp");
    let home = base.join("home");
    for d in [&scratch, &home] {
        std::fs::create_dir_all(d).unwrap();
    }
    for d in ["src/worker", "test", "public", "scripts", "node_modules"] {
        std::fs::create_dir_all(worktree.join(d)).unwrap();
    }
    for f in [
        "package.json",
        "README.md",
        "SPEC.md",
        "AGENTS.md",
        "CLAUDE.md",
        "CONTRIBUTING.md",
        ".gitignore",
        "wrangler.toml",
    ] {
        std::fs::write(worktree.join(f), "x\n").unwrap();
    }
    let sep = |ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                '\'' | '"' | ';' | '|' | '&' | '(' | ')' | '<' | '>' | ',' | '{' | '}' | '='
            )
    };
    for c in cmds {
        for tok in c.split(sep).map(|t| t.trim_end_matches(':')) {
            let named = !tok.is_empty()
                && !tok.starts_with(['/', '-', '.', '~', '$', '*'])
                && !tok.contains("..")
                && !tok.contains(['*', '$'])
                && tok
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._/@-".contains(&b))
                && (tok.contains('/')
                    || tok.rsplit_once('.').is_some_and(|(_, e)| {
                        matches!(
                            e,
                            "js" | "mjs"
                                | "json"
                                | "md"
                                | "toml"
                                | "css"
                                | "html"
                                | "csv"
                                | "ts"
                                | "txt"
                                | "py"
                                | "sh"
                                | "jsonc"
                                | "lock"
                                | "yaml"
                                | "yml"
                        )
                    }));
            if !named {
                continue;
            }
            let p = worktree.join(tok);
            if tok.ends_with('/') || !tok.rsplit('/').next().unwrap_or("").contains('.') {
                let _ = std::fs::create_dir_all(&p);
            } else if let Some(parent) = p.parent() {
                if std::fs::create_dir_all(parent).is_ok() && !p.exists() {
                    let _ = std::fs::write(&p, "x\n");
                }
            }
        }
    }
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(["-c", "user.email=t@e", "-c", "user.name=t"])
            .args(args)
            .current_dir(&worktree)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    Run {
        _tmp: tmp,
        worktree,
        scratch,
        home,
    }
}

fn bash(cmd: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "replay".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": cmd }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

fn argv(cmd: &str) -> Vec<String> {
    cmd.split_whitespace().map(str::to_owned).collect()
}

/// One replayed command at both layers.
struct Row {
    name: &'static str,
    index: usize,
    runs: bool,
    line: String,
}

fn replay(commands: &[Vec<String>], fixtures: &[&'static str]) -> Vec<Row> {
    let mut rows = Vec::new();
    for name in fixtures {
        let cmds = corpus(name);
        let run = run_for(&cmds);
        let policy = ReadPolicy {
            dial: 75,
            worktree_edits: true,
            scratch_dir: Some(run.scratch.clone()),
            commands: commands.to_vec(),
            ..Default::default()
        };
        let ctx = MatchContext::for_run(&run.worktree)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_cwd(&run.worktree)
            .with_scratch_root(&run.scratch)
            .with_test_commands(commands.to_vec());
        for (index, cmd) in cmds.iter().enumerate() {
            let cmd = run.fill(cmd);
            let req = bash(&cmd);
            let runs = policy.allows(Some(&run.worktree), &req);
            let governance = is_governance_command(&cmd, &InheritedEnv::empty_known());
            let matcher = classify_call_with_map(
                shipped_matrix(),
                &ctx,
                &ToolCall::Bash {
                    command: cmd.clone(),
                },
                CommandMap::builtin_ref(),
                &ShippedLevels,
            );
            let d = policy.classify_decision("", "", Some(&run.worktree), &req);
            let mut line = format!(
                "{name}#{index}\t{}\tgov={governance}\tmatcher={}:{}\tpolicy={}:{:?}{}",
                if runs { "RUN" } else { "ASK" },
                matcher.action_id,
                matcher.level,
                d.action.primary.action_id,
                d.action.primary.level,
                if d.action.primary.out_of_scope {
                    "/oos"
                } else {
                    ""
                },
            );
            for e in &d.action.additional {
                let _ = write!(line, "\t+{}:{:?}", e.action_id, e.level);
            }
            rows.push(Row {
                name,
                index,
                runs,
                line,
            });
        }
    }
    rows
}

fn dump(rows: &[Row], tag: &str) {
    if let Some(out) = std::env::var_os("TAMMA_REPLAY_OUT") {
        let text: String = rows.iter().map(|r| format!("{}\n", r.line)).collect();
        std::fs::write(format!("{}.{tag}", PathBuf::from(out).display()), text).unwrap();
    }
}

fn asks(rows: &[Row]) -> Vec<usize> {
    rows.iter().filter(|r| !r.runs).map(|r| r.index).collect()
}

const TABBY: &str = "tamma-tabby-v0125-smoke";

/// The tabby benchmark at 75. Before #353 it asked 13 times with its checks confirmed: rows 9
/// and 21, heredoc appends to test files, asked because the governance check and #315's floor
/// read the heredoc body as commands. They now run like the same write through Edit.
#[test]
fn tabby_at_75_runs_its_heredoc_writes() {
    let confirmed = replay(&[argv("npm test"), argv("npm run lint")], &[TABBY]);
    assert_eq!(
        asks(&confirmed),
        vec![5, 10, 12, 14, 15, 16, 17, 18, 19, 20, 23],
        "11 of 24 ask (13 before #353)"
    );
    // Nothing confirmed: the test command (row 3) and `npm run lint` (row 21) are code nobody
    // confirmed, which asks until the sandbox; row 9 is a plain append and runs.
    let bare = replay(&[], &[TABBY]);
    assert_eq!(
        asks(&bare),
        vec![3, 5, 10, 12, 14, 15, 16, 17, 18, 19, 20, 21, 23]
    );
}

/// The governance check over every corpus row. 85 rows matched before #353; 30 of them were
/// heredoc bodies written to a file (test files mentioning `eval`, `node` or `config`). Every
/// row left still matches: inline code read through an interpreter, `python3 - <<'EOF'`
/// scripts, and the like. A row that leaves this list is a change to review.
#[test]
fn governance_rows_in_the_corpus() {
    // Not here (gridcalc v0.1.54): the 17 rows whose only governance word is the code's own
    // member name next to an interpreter (`Object.keys(d)`, `d.migratedFrom.grid` beside
    // `keys`), with no `tamma` word; e.g. claude-code-s0#275, #393, #643, codex-s0#115,
    // tamma-tabby-v0125-smoke#19. A governance word passed as an argument still counts.
    let expected = [
        "claude-code-s0#8",
        "claude-code-s0#23",
        "claude-code-s0#24",
        "claude-code-s0#29",
        "claude-code-s0#40",
        "claude-code-s0#136",
        "claude-code-s0#167",
        "claude-code-s0#185",
        "claude-code-s0#188",
        "claude-code-s0#197",
        "claude-code-s0#205",
        "claude-code-s0#224",
        "claude-code-s0#267",
        "claude-code-s0#278",
        "claude-code-s0#279",
        "claude-code-s0#321",
        "claude-code-s0#340",
        "claude-code-s0#343",
        "claude-code-s0#346",
        "claude-code-s0#363",
        "claude-code-s0#533",
        "claude-code-s0#541",
        "claude-code-s0#544",
        "claude-code-s0#554",
        "claude-code-s0#558",
        "claude-code-s0#559",
        "claude-code-s0#583",
        "claude-code-s0#607",
        "claude-code-s0#629",
        "claude-code-s0#667",
        // #675 named `src/respond.js` beside `node`: a path segment is not an argument to
        // `tamma` (gridcalc v0.1.54 ask 59).
        "claude-code-s0#810",
        "codex-s0#117",
        "codex-s0#121",
        "codex-s0#126",
        "codex-s0#129",
        "codex-s0#139",
        "codex-s0#141",
    ];
    let mut rows = 0;
    let mut found = Vec::new();
    for name in FIXTURES {
        let cmds = corpus(name);
        let run = run_for(&[]);
        for (index, cmd) in cmds.iter().enumerate() {
            rows += 1;
            if is_governance_command(&run.fill(cmd), &InheritedEnv::empty_known()) {
                found.push(format!("{name}#{index}"));
            }
        }
    }
    assert_eq!(rows, 1182);
    assert_eq!(found, expected);
}

/// The whole corpus through the policy, with nothing confirmed and with the tabby checks
/// confirmed. Writes the decisions to `TAMMA_REPLAY_OUT.{bare,confirmed}` when set.
#[test]
#[ignore = "minutes: run with --ignored for a before/after diff"]
fn corpus_replays_through_the_policy_at_75() {
    let bare = replay(&[], FIXTURES);
    dump(&bare, "bare");
    let confirmed = replay(&[argv("npm test"), argv("npm run lint")], FIXTURES);
    dump(&confirmed, "confirmed");
    assert_eq!(bare.len(), 1182);
    let tabby = |rows: &[Row]| rows.iter().filter(|r| r.name == TABBY && !r.runs).count();
    eprintln!(
        "runs: {} bare, {} confirmed; tabby asks: {} bare, {} confirmed",
        bare.iter().filter(|r| r.runs).count(),
        confirmed.iter().filter(|r| r.runs).count(),
        tabby(&bare),
        tabby(&confirmed),
    );
}
