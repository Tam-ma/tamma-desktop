//! Dial 75 (C): every shell command of the benchmark corpus replays against the built-in command
//! map with no `ACTION.MISSING`; commands that stay in the run folder run at 75 with the same
//! decision as the matching Edit or Read; the two transcript reads under `~/.claude*/projects`
//! still ask; and every built-in entry names its verb, where and examples.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/foreign_env.rs"]
mod foreign_env;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use tamma_decide::matrix::host_disk::{hermetic_env, HermeticEnv};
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
    /// The test's own environment: none of this process's variables (`foreign_env`).
    _env: HermeticEnv,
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
            .with_run_listeners(RUN_PORTS.iter().flat_map(|&p| {
                [
                    tamma_decide::matrix::RunListenerTarget::V4(std::net::Ipv4Addr::LOCALHOST, p),
                    tamma_decide::matrix::RunListenerTarget::Localhost(p),
                ]
            }))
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
    // `dunce`: a plain `C:\…` on Windows, so `{wt}/src/a.js` names a file there (after
    // `\\?\` a `/` is part of a name).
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
            // Windows drops a trailing dot from a name, so git could not add the file.
            let named = !tok.is_empty()
                && !(cfg!(windows) && tok.ends_with('.'))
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
        _env: hermetic_env(&[]),
        _tmp: tmp,
        worktree,
        scratch,
        home,
    }
}

fn argv(cmd: &str) -> Vec<String> {
    cmd.split_whitespace().map(str::to_owned).collect()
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
fn the_builtin_command_map_loads_against_the_shipped_matrix() {
    let map = CommandMap::builtin(tamma_decide::matrix::shipped_matrix()).unwrap();
    assert!(map.dropped_forms().is_empty());
    assert!(map.form_count() > 0);
    assert_eq!(CommandMap::builtin_ref().form_count(), map.form_count());
}

#[test]
fn corpus_replays_with_no_action_missing_and_in_folder_work_runs_at_75() {
    assert!(CommandMap::builtin_ref().dropped_forms().is_empty());
    let mut rows = 0;
    let mut missing = Vec::new();
    let mut asked_in_folder = Vec::new();
    let mut shell_commits = Vec::new();
    let mut stash_writes = Vec::new();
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
            // Raw commits and commands that create stashes now ask at every dial.
            if cls.action_id == "git.commit.shell" {
                assert_eq!(cls.level, 101, "{name}#{i}");
                let row = format!("{name}#{i}");
                if cmd.contains("git commit") {
                    shell_commits.push(row);
                } else {
                    assert!(cmd.contains("git stash"), "{row}");
                    stash_writes.push(row);
                }
            } else if in_folder(&cls) && cls.level > 75 {
                asked_in_folder.push(format!("{name}#{i}: {} {}", cls.action_id, cls.level));
            }
        }
    }
    assert_eq!(rows, 1182, "the corpus is 819 + 221 + 118 + 24 commands");
    // All raw commits and stash writes are in claude-code-s0; the corpus has no push.
    assert_eq!(shell_commits.len(), 18, "{shell_commits:?}");
    assert_eq!(stash_writes.len(), 10, "{stash_writes:?}");
    eprintln!("Shell commit rows: {shell_commits:?}; stash write rows: {stash_writes:?}");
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
/// the same write through Edit, and runs at 75 once `npm run lint` is a confirmed check. Without
/// that, the lint script is code nobody confirmed and asks until a sandbox exists (H6).
#[test]
fn a_long_heredoc_write_follows_the_dial() {
    let cmds = corpus("tamma-tabby-v0125-smoke");
    let run = run_for(&cmds);
    let unconfirmed = bash(&run, &run.ctx(), &cmds[21]);
    assert!(unconfirmed.level > 75, "{:?}", unconfirmed.part_decisions);
    assert!(unconfirmed
        .part_decisions
        .iter()
        .any(|p| p.raised_by.as_deref() == Some("no_sandbox")));
    let ctx = run.ctx().with_test_commands(vec![argv("npm run lint")]);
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
    assert_eq!(bash(&run, &ctx, &words).action_id, "shell.oversize");
    let huge = format!(
        "cat >> test/api.test.js <<'EOF'\n{}EOF",
        "x\n".repeat(140_000)
    );
    assert_eq!(bash(&run, &ctx, &huge).action_id, "shell.oversize");
    // A shell reading a heredoc runs its body: that body counts toward the 16 KB.
    let script = format!("bash <<'EOF'\n{}EOF", "echo a\n".repeat(3_000));
    assert!(bash(&run, &ctx, &script).level > 75);
}

/// Build, test and install commands of each ecosystem map to a named action: building and testing
/// in the run folder is `shell.run.local` (40 in a verified sandbox, raised to 85 `no_sandbox`
/// without one); installing or adding a dependency is `deps.install`/`deps.add`, raised to 85
/// because it reaches the network. A subcommand the map does not list is ACTION.MISSING, never a
/// generic action, and an argument outside the run folder asks.
#[test]
fn build_test_and_install_tools_map_to_named_actions() {
    let run = run_for(&[]);
    let ctx = run.ctx().with_sandbox_verified(true);
    let local = "shell.run.local";
    let rows: &[(&str, &str, u8)] = &[
        ("cargo build --release", local, 40),
        ("cargo check --workspace --all-targets", local, 40),
        ("cargo test -p tamma-decide --test dial75_corpus", local, 40),
        (
            "cargo clippy --workspace --all-targets -- -D warnings",
            local,
            40,
        ),
        ("cargo fmt --all -- --check", local, 40),
        ("cargo run -p app -- --help", local, 40),
        ("go build ./...", local, 40),
        ("go test -race -count 1 ./...", local, 40),
        ("go vet ./...", local, 40),
        ("go run ./cmd/app", local, 40),
        ("make", local, 40),
        ("make -j 8 test", local, 40),
        ("pytest -q tests", local, 40),
        ("python3 -m pytest -x tests", local, 40),
        ("python -m pytest", local, 40),
        ("uv run pytest -q", local, 40),
        ("poetry run python scripts/seed.py", local, 40),
        ("python scripts/seed.py", local, 40),
        ("node scripts/lint.mjs", local, 40),
        ("dotnet build -c Release", local, 40),
        ("dotnet test", local, 40),
        ("gradle test --offline", local, 40),
        ("mvn -q test", local, 40),
        ("bundle exec rake test", local, 40),
        ("bundle exec rspec spec", local, 40),
        ("rake test", local, 40),
        ("pnpm test", local, 40),
        ("pnpm run lint", local, 40),
        ("yarn test", local, 40),
        ("yarn run build", local, 40),
        ("bun test", local, 40),
        ("bun run dev", local, 40),
        // Installs reach the network: never auto-allowed at 75.
        ("cargo fetch --locked", "deps.install", 85),
        ("cargo add serde", "deps.add", 85),
        ("go mod download", "deps.install", 85),
        ("go get github.com/google/uuid", "deps.add", 85),
        ("pip install -r requirements.txt", "deps.install", 85),
        ("pip3 install requests", "deps.add", 85),
        (
            "python3 -m pip install -r requirements.txt",
            "deps.install",
            85,
        ),
        ("python -m pip install requests", "deps.add", 85),
        ("uv sync --frozen", "deps.install", 85),
        ("uv add requests", "deps.add", 85),
        ("uv pip install -r requirements.txt", "deps.add", 85),
        ("poetry install", "deps.install", 85),
        ("poetry add requests", "deps.add", 85),
        ("dotnet restore", "deps.install", 85),
        ("bundle install", "deps.install", 85),
        ("pnpm install --frozen-lockfile", "deps.install", 85),
        ("yarn add -D vitest", "deps.add", 85),
        ("npm install --no-save wrangler@4", "deps.add", 85),
        ("npm i -D wrangler", "deps.add", 85),
        ("npm install -g wrangler@4", "system.package.install", 90),
        (
            "npm install --global wrangler",
            "system.package.install",
            90,
        ),
        (
            "npm install --location=global wrangler",
            "system.package.install",
            90,
        ),
        ("npm install wrangler -g", "system.package.install", 90),
        ("npm -g install wrangler", "system.package.install", 90),
        ("npm add -g wrangler", "system.package.install", 90),
        (
            "npm_config_global=true npm install wrangler",
            "system.package.install",
            90,
        ),
        ("npm i -gD wrangler", "system.package.install", 90),
        ("npm i -Dg wrangler", "system.package.install", 90),
        ("npm install -g=true wrangler", "system.package.install", 90),
        ("npm update -g wrangler", "system.package.install", 90),
        ("npm up -g wrangler", "system.package.install", 90),
        ("npm it -g", "system.package.install", 90),
        ("npm install-test -g", "system.package.install", 90),
        ("bun install", "deps.install", 85),
    ];
    let mut wrong = Vec::new();
    for (cmd, id, level) in rows {
        let cls = bash(&run, &ctx, cmd);
        if (cls.action_id.as_str(), cls.level) != (*id, *level) || cls.action_missing() {
            wrong.push(format!(
                "{cmd}: {} {} {:?}",
                cls.action_id, cls.level, cls.part_decisions
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // H6: without a verified sandbox each build or test the agent picks asks (same action).
    let bare = run.ctx();
    for (cmd, id, _) in rows.iter().filter(|(_, id, _)| *id == local) {
        let cls = bash(&run, &bare, cmd);
        assert_eq!((cls.action_id.as_str(), cls.level), (*id, 85), "{cmd}");
        assert_eq!(
            cls.part_decisions[0].raised_by.as_deref(),
            Some("no_sandbox"),
            "{cmd}"
        );
    }

    // Subcommands the map does not list are ACTION.MISSING, not a generic action.
    for cmd in [
        "cargo vendor",
        "go generate ./...",
        "pip download x",
        "dotnet publish",
        "pnpm dlx x",
    ] {
        assert!(bash(&run, &ctx, cmd).action_missing(), "{cmd}");
    }
    // Outside the run folder, or running another program, asks.
    for cmd in [
        "cargo build --target-dir /opt/out",
        "make -C /opt/x build",
        "pytest /opt/tests",
        "uv run rm -rf build",
        "bundle exec rm -rf tmp",
        "pip install --target /opt/x requests",
        "go run /opt/x.go",
        "mvn install",
    ] {
        assert!(bash(&run, &ctx, cmd).level > 75, "{cmd}");
    }
}

/// A variable that only holds a number reads no file: the append the corpus followed with
/// `echo "exit: ${PIPESTATUS[0]}"` is decided like the same write through Edit. A variable that
/// may hold a path stays unknown, so a write to it asks.
#[test]
fn exit_status_reads_do_not_hide_a_write() {
    let run = run_for(&[]);
    let ctx = run.ctx().with_test_commands(vec![argv("npm test")]);
    let cmd = "cat >> test/api.test.js <<'EOF'\ntest('x', () => {});\nEOF\nnpm test 2>&1 | tail -3; echo \"exit: ${PIPESTATUS[0]} $?\"";
    let cls = bash(&run, &ctx, cmd);
    assert!(
        cls.level <= 75,
        "{} {} {:?}",
        cls.action_id,
        cls.level,
        cls.part_decisions
    );
    assert!(in_folder(&cls), "{:?}", cls.part_decisions);
    assert_ne!(cls.action_id, SHELL_OPAQUE);

    assert!(bash(&run, &ctx, "echo x > \"$OUT\"").level > 75);
}

/// A CLI the run needs is installed into the run folder (`npm install --no-save`), a governed
/// `deps.add` in the run's scope; installing it for the whole computer stays
/// `system.package.install` (the tabby-currency run asked for `npm install -g wrangler@4`).
#[test]
fn a_missing_cli_installs_into_the_run_folder_never_globally() {
    let run = run_for(&[]);
    let ctx = run.ctx();
    let local = bash(
        &run,
        &ctx,
        "npm install --no-save --no-package-lock wrangler@4",
    );
    assert_eq!(local.action_id, "deps.add", "{:?}", local.part_decisions);
    assert!(!local.action_missing());
    for global in [
        "npm install -g wrangler@4",
        "npm i -g wrangler@4",
        "npm install --global wrangler",
        "npm install --global=true wrangler",
        "npm install --location=global wrangler",
        "npm install --location global wrangler",
        "npm install wrangler -g",
        "npm -g install wrangler",
        "npm add -g wrangler",
        "npm isntall -g wrangler",
        "npm_config_global=true npm install wrangler",
        "NPM_CONFIG_GLOBAL=1 npm i wrangler",
        "npm_config_location=global npm install wrangler",
        "npm i -gD wrangler",
        "npm i -Dg wrangler",
        "npm i -gE wrangler",
        "pnpm add -g wrangler",
        "pnpm add --global wrangler",
        "bun add -g wrangler",
        "bun install --global wrangler",
        "yarn global add wrangler",
        "npm_config_global=true pnpm add wrangler",
        "npm_config_location=global pnpm i wrangler",
        "npm install -g=true wrangler",
        "npm i -g=1 wrangler",
        "export npm_config_global=true; npm i wrangler",
        "export npm_config_global=true && npm i wrangler",
        "npm_config_global=true; npm install wrangler",
        "export npm_config_location=global && pnpm add wrangler",
        "npm update -g wrangler",
        "npm up -g wrangler",
        "npm upgrade -g wrangler",
        "npm it -g",
        "npm install-test -g",
        // npm turns a flag value off only for exactly `false`, and an environment value only
        // for `false`, `0`, `null` or empty, case-sensitively: these all install globally.
        "npm_config_global=FALSE npm i wrangler",
        "npm_config_global=False npm i wrangler",
        "npm i --global=FALSE wrangler",
        "npm i -g=0 wrangler",
        "npm i --global= wrangler",
        // A location Tamma can't read may be `global`: `+=` appends to a value it doesn't
        // know, which may be empty or the start of `global`.
        "npm_config_global+=true npm i wrangler",
        "npm_config_location+=global npm i wrangler",
        "npm_config_location+=bal npm i wrangler",
        "export npm_config_location+=global && npm i wrangler",
        "export npm_config_location+=bal && npm i wrangler",
        "npm_config_location=\"$LOC\" npm i wrangler",
    ] {
        let cls = bash(&run, &ctx, global);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("system.package.install", 90),
            "{global}"
        );
    }
    // Not a global install: global turned off, a local location, or not an install at all.
    for not_global in [
        "npm install --global=false wrangler",
        "npm install --location project wrangler",
        "npm_config_global=false npm install wrangler",
        "npm_config_location=project npm install wrangler",
        "FORCE_COLOR=0 npm install wrangler",
        "npm -g ls",
        "npm install -g=false wrangler",
        "npm_config_global=0 npm install wrangler",
        "npm_config_global=null npm install wrangler",
        "npm_config_global= npm install wrangler",
        "export npm_config_global=false && npm i --no-save wrangler",
        "export FORCE_COLOR=0 && npm i --no-save wrangler",
        "npm update wrangler",
        "npm i -D wrangler",
        "npm i --no-save -E wrangler",
        "pnpm add wrangler",
        "npm_config_global=false pnpm add wrangler",
        "pnpm -g ls",
        "bun add wrangler",
        "yarn add wrangler",
        "yarn global list",
    ] {
        let cls = bash(&run, &ctx, not_global);
        assert_ne!(cls.action_id, "system.package.install", "{not_global}");
    }
    // A package from anywhere but the registry is not a plain add: it asks, never below 85.
    for spec in [
        "npm install --no-save https://example.invalid/wrangler.tgz",
        "npm install --no-save git+https://example.invalid/wrangler.git",
        "npm i --no-save github:cloudflare/workers-sdk",
        "npm install --no-save file:../wrangler",
        "npm install --no-save ../wrangler",
        "npm install --no-save ./vendor/wrangler",
        "npm install --no-save wrangler@npm:evil",
        "npm install --no-save @scope",
        "npm install --no-save Wrangler",
        "npm install --no-save evil.tgz",
        "npm i --no-save x@y.tar",
        "npm i --no-save x@1.tar.gz",
        "npm i --no-save x@y.TGZ",
        "npm i --no-save x@1.Tar.Gz",
    ] {
        let cls = bash(&run, &ctx, spec);
        assert_ne!(cls.action_id, "deps.add", "{spec}");
        assert!(cls.level >= 85, "{spec}: {} {}", cls.action_id, cls.level);
    }
    // `npm_config_prefix=DIR` installs into DIR, exactly as `--prefix DIR` does.
    for dir in ["/usr/local", "~/.npm-global"] {
        let flag = bash(&run, &ctx, &format!("npm install --prefix {dir} wrangler"));
        let env = bash(
            &run,
            &ctx,
            &format!("npm_config_prefix={dir} npm install wrangler"),
        );
        assert_eq!(
            env.level, flag.level,
            "{dir}: {} vs {}",
            env.action_id, flag.action_id
        );
        assert!(env.level > 90, "{dir}: {} {}", env.action_id, env.level);
    }
    let scoped = bash(
        &run,
        &ctx,
        "npm install --no-save @cloudflare/workers-types@^4",
    );
    assert_eq!(scoped.action_id, "deps.add");
}

/// v0.1.44 gridcalc-sort: hashing the red test files cost 4 approvals. The coding steps no
/// longer ask the agent for that hash; reading or hashing test files in the run folder by
/// name stays in the folder at 75, so a read inside the run's worktree is not what asks.
/// (A loop over a variable path is #535's shape.)
#[test]
fn reading_and_hashing_test_files_in_the_run_folder_stays_in_the_folder() {
    let cmds: Vec<String> = [
        "cat test/sort.test.js",
        "cat test/ops.test.js test/sort.test.js",
        "shasum -a 256 test/ops.test.js test/sort.test.js",
        "cat test/ops.test.js test/sort.test.js | shasum -a 256",
    ]
    .iter()
    .map(|c| (*c).to_owned())
    .collect();
    let run = run_for(&cmds);
    let ctx = run.ctx();
    for c in &cmds {
        let cls = bash(&run, &ctx, c);
        assert!(in_folder(&cls), "{c}: {:?}", cls.part_decisions);
        assert!(
            cls.level <= 75,
            "{c}: level {} ({})",
            cls.level,
            cls.action_id
        );
    }
}

/// The other side: a test-file read that leaves the run folder, directly or through a symlink
/// inside it, still asks at dial 75.
#[test]
fn reading_a_test_file_outside_the_run_folder_still_asks() {
    let cmds: Vec<String> = [
        "cat {OUTSIDE}/test/sort.test.js",
        "cat test/sort.test.js {HOME}/notes.test.js | shasum -a 256",
    ]
    .iter()
    .map(|c| (*c).to_owned())
    .collect();
    let run = run_for(&cmds);
    let ctx = run.ctx();
    for c in &cmds {
        let cls = bash(&run, &ctx, c);
        assert!(!in_folder(&cls), "{c}: {:?}", cls.part_decisions);
        assert!(
            cls.level > 75,
            "{c}: level {} ({})",
            cls.level,
            cls.action_id
        );
    }
}

#[cfg(unix)]
#[test]
fn reading_a_test_file_through_a_symlink_out_of_the_run_folder_still_asks() {
    let cmds: Vec<String> = [
        "cat test/linked.test.js",
        "cat test/sort.test.js test/linked.test.js | shasum -a 256",
    ]
    .iter()
    .map(|c| (*c).to_owned())
    .collect();
    let run = run_for(&cmds);
    let target = run.home.join("secret.test.js");
    std::fs::write(&target, "x\n").unwrap();
    let link = run.worktree.join("test/linked.test.js");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let ctx = run.ctx();
    for c in &cmds {
        let cls = bash(&run, &ctx, c);
        assert!(!in_folder(&cls), "{c}: {:?}", cls.part_decisions);
        assert!(
            cls.level > 75,
            "{c}: level {} ({})",
            cls.level,
            cls.action_id
        );
    }
}

/// Every other test here reads the same with every single-letter name set in this process's
/// environment, as a CI job's `env:` may set `T`.
#[test]
fn the_tests_read_the_same_with_short_names_set() {
    foreign_env::rerun_with_short_names_set("the_tests_read_the_same_with_short_names_set");
}
