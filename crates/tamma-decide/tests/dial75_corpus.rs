//! Dial 75 (C): every shell command of the benchmark corpus replays against the built-in command
//! map with no `ACTION.MISSING`; commands that stay in the run folder run at 75 with the same
//! decision as the matching Edit or Read; the two transcript reads under `~/.claude*/projects`
//! still ask; and every built-in entry names its verb, where and examples.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use tamma_decide::matrix::{
    classify_call, classify_call_with_map, shipped_matrix, ActionWhere, Classification, CommandMap,
    MatchContext, ShippedLevels, ToolCall, ACTION_MISSING, BUILTIN_COMMAND_MAP_TOML, SHELL_OPAQUE,
};

const FIXTURES: &[&str] = &[
    "antigravity-s0",
    "claude-code-s0",
    "codex-s0",
    "tamma-tabby-v0125-smoke",
];

/// Loopback ports the benchmark runs' own servers listened on (B8).
const RUN_PORTS: &[u16] = &[
    18787, 18796, 3199, 3911, 3917, 8787, 8791, 8799, 9333, 9337, 9339, 18765, 18976, 3106, 3188,
    3197, 3198, 8792,
];

struct Run {
    _tmp: tempfile::TempDir,
    worktree: PathBuf,
    scratch: PathBuf,
    home: PathBuf,
}

impl Run {
    fn ctx(&self) -> MatchContext {
        MatchContext::for_run(&self.worktree)
            .with_cwd(&self.worktree)
            .with_home_dir(&self.home)
            .with_scratch_root(&self.scratch)
            .with_run_ports(RUN_PORTS.to_vec())
    }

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

fn corpus(name: &str) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/shell-corpus")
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

/// A run folder shaped like the benchmark project: a git checkout holding every relative file a
/// command names, as the real run's did.
fn run_for(cmds: &[String]) -> Run {
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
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

fn bash(run: &Run, ctx: &MatchContext, cmd: &str) -> Classification {
    classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Bash {
            command: run.fill(cmd),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    )
}

/// Every part lands only in the run folder and nothing raised it.
fn in_folder(cls: &Classification) -> bool {
    let matrix = shipped_matrix();
    !cls.part_decisions.is_empty()
        && cls.part_decisions.iter().all(|p| {
            p.raised_by.is_none()
                && p.action_id != SHELL_OPAQUE
                && p.action_id != "unknown"
                && matrix.action_by_id(&p.action_id).is_some_and(|a| {
                    !a.where_.is_empty() && a.where_.iter().all(|w| *w == ActionWhere::In)
                })
        })
}

#[test]
fn corpus_replays_with_no_action_missing_and_in_folder_work_runs_at_75() {
    assert!(CommandMap::builtin_ref().dropped_forms().is_empty());
    let mut rows = 0;
    let mut missing = Vec::new();
    let mut asked_in_folder = Vec::new();
    for name in FIXTURES {
        let cmds = corpus(name);
        assert!(!cmds.is_empty(), "{name}");
        let run = run_for(&cmds);
        let ctx = run.ctx();
        for (i, cmd) in cmds.iter().enumerate() {
            rows += 1;
            let cls = bash(&run, &ctx, cmd);
            if cls.action_missing() {
                let parts: Vec<String> = cls
                    .part_decisions
                    .iter()
                    .filter(|p| p.reason == ACTION_MISSING)
                    .map(|p| format!("{} {:?}", p.command, p.subcommand))
                    .collect();
                missing.push(format!("{name}#{i}: {parts:?}"));
            }
            if in_folder(&cls) && cls.level > 75 {
                asked_in_folder.push(format!("{name}#{i}: {} {}", cls.action_id, cls.level));
            }
        }
    }
    assert_eq!(rows, 1182, "the corpus is 819 + 221 + 118 + 24 commands");
    assert!(
        missing.is_empty(),
        "ACTION.MISSING:\n{}",
        missing.join("\n")
    );
    assert!(
        asked_in_folder.is_empty(),
        "in-folder commands that would ask at 75:\n{}",
        asked_in_folder.join("\n")
    );
}

#[test]
fn transcript_reads_still_ask() {
    let cmds = corpus("tamma-tabby-v0125-smoke");
    let run = run_for(&cmds);
    let ctx = run.ctx();
    for row in [10, 12] {
        let cls = bash(&run, &ctx, &cmds[row]);
        assert!(
            cls.level > 75,
            "tabby row {row}: {} {}",
            cls.action_id,
            cls.level
        );
        assert!(!cls.action_missing(), "tabby row {row}");
    }
}

#[test]
fn shell_and_edit_agree_in_the_run_folder() {
    let run = run_for(&[]);
    let ctx = run.ctx();
    let matrix = shipped_matrix();
    let wt = run.worktree.to_string_lossy().into_owned();
    for (shell, call) in [
        (
            "echo x > src/a.js",
            ToolCall::Edit {
                path: format!("{wt}/src/a.js"),
            },
        ),
        (
            "touch src/new.js",
            ToolCall::Edit {
                path: format!("{wt}/src/new.js"),
            },
        ),
        (
            "cat >> test/api.test.js <<'EOF'\ntest('x', () => {});\nEOF",
            ToolCall::Edit {
                path: format!("{wt}/test/api.test.js"),
            },
        ),
        (
            "printf 'x\\n' >> src/a.js",
            ToolCall::Edit {
                path: format!("{wt}/src/a.js"),
            },
        ),
        (
            "echo x | tee -a src/a.js",
            ToolCall::Edit {
                path: format!("{wt}/src/a.js"),
            },
        ),
        (
            "sed -i '' 's/a/b/' src/a.js",
            ToolCall::Edit {
                path: format!("{wt}/src/a.js"),
            },
        ),
        (
            "cat README.md",
            ToolCall::Read {
                path: format!("{wt}/README.md"),
            },
        ),
        (
            "cat {HOME}/notes.txt",
            ToolCall::Read {
                path: format!("{}/notes.txt", run.home.display()),
            },
        ),
    ] {
        let by_shell = bash(&run, &ctx, shell);
        let by_tool = classify_call(matrix, &ctx, &call);
        assert_eq!(
            (by_shell.action_id.as_str(), by_shell.level),
            (by_tool.action_id.as_str(), by_tool.level),
            "{shell}"
        );
    }
}

#[test]
fn every_builtin_entry_names_verb_where_and_examples_the_matcher_knows() {
    let doc: toml::Value = toml::from_str(BUILTIN_COMMAND_MAP_TOML).unwrap();
    let forms = doc["form"].as_array().unwrap();
    let run = run_for(&[]);
    let ctx = run.ctx();
    let mut problems = Vec::new();
    let mut ids = BTreeSet::new();
    for f in forms {
        let id = f["id"].as_str().unwrap();
        assert!(ids.insert(id.to_owned()), "duplicate form id {id}");
        let list = |k: &str| f.get(k).and_then(toml::Value::as_array).map_or(0, Vec::len);
        if list("verb") == 0 || list("where") == 0 || list("verb") != list("where") {
            problems.push(format!("{id}: verb/where"));
        }
        let examples = f
            .get("examples")
            .and_then(|e| e.get("match"))
            .and_then(toml::Value::as_array)
            .cloned()
            .unwrap_or_default();
        if examples.is_empty() {
            problems.push(format!("{id}: no match example"));
        }
        // The real matcher, not just the load-time check: an example's program and subcommand
        // are known to the map (never ACTION.MISSING).
        for ex in examples.iter().filter_map(toml::Value::as_str) {
            if bash(&run, &ctx, ex).action_missing() {
                problems.push(format!("{id}: `{ex}` is ACTION.MISSING"));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// A long heredoc is data: the 16 KB cap is on the command text that runs, so the append the
/// tabby run waited on at 17:20:54 (row 21, a 16 KB heredoc then `npm run lint`) is decided like
/// the same write through Edit, and runs at 75.
#[test]
fn a_long_heredoc_write_follows_the_dial() {
    let cmds = corpus("tamma-tabby-v0125-smoke");
    let run = run_for(&cmds);
    let ctx = run.ctx();
    assert!(cmds[21].len() > 16 * 1024, "row 21 is the long heredoc");
    let cls = bash(&run, &ctx, &cmds[21]);
    assert!(cls.level <= 75, "{} {}", cls.action_id, cls.level);
    assert!(in_folder(&cls), "{:?}", cls.part_decisions);

    let body = "const x = 1;\n".repeat(2_000);
    let long = format!("cat >> test/api.test.js <<'EOF'\n{body}EOF");
    let by_shell = bash(&run, &ctx, &long);
    let by_edit = classify_call(
        shipped_matrix(),
        &ctx,
        &ToolCall::Edit {
            path: format!("{}/test/api.test.js", run.worktree.display()),
        },
    );
    assert_eq!(
        (by_shell.action_id.as_str(), by_shell.level),
        (by_edit.action_id.as_str(), by_edit.level)
    );

    // What still fails closed: command text that runs past 16 KB, and a script past 256 KB.
    let words = format!("echo {}", "a ".repeat(9_000));
    assert_eq!(bash(&run, &ctx, &words).action_id, "unknown");
    let huge = format!(
        "cat >> test/api.test.js <<'EOF'\n{}EOF",
        "x\n".repeat(140_000)
    );
    assert_eq!(bash(&run, &ctx, &huge).action_id, "unknown");
    // A shell reading a heredoc runs its body: that body counts toward the 16 KB.
    let script = format!("bash <<'EOF'\n{}EOF", "echo a\n".repeat(3_000));
    assert!(bash(&run, &ctx, &script).level > 75);
}
