//! The gridcalc v0.1.54 benchmark's layout and its 69 asks, shared by the tests that read them
//! (`gridcalc_v0154_classify`) and the one that times them (`gridcalc_v0154_latency`, a binary
//! of its own so that no other test runs beside it).
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use tamma_decide::matrix::host_disk::{hermetic_env, HermeticEnv};
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, Classification, CommandMap, LocalServiceClass,
    MatchContext, RunListenerTarget, ShippedLevels, ToolCall,
};

#[allow(dead_code)]
pub mod asks {
    include!("../fixtures/gridcalc_v0154/asks.rs");
}

#[allow(dead_code)]
pub mod more {
    include!("../fixtures/gridcalc_v0154/asks_more.rs");
}

/// The benchmark's layout: a worktree of the project under Tamma's state folder, and the run's
/// scratch folder (the sandbox's `$TMPDIR`) beside it.
pub struct Layout {
    /// The test's own environment: none of this process's variables (`foreign_env`).
    pub _env: HermeticEnv,
    pub _tmp: tempfile::TempDir,
    pub home: PathBuf,
    pub state: PathBuf,
    pub wt: PathBuf,
    pub scratch: PathBuf,
    pub base: String,
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@e", "-c", "user.name=t"])
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

pub fn layout() -> Layout {
    let env = hermetic_env(&[]);
    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = base_dir.join("home");
    let state = home.join(".tamma-bench/h/u1gridcalc-sort1");
    let wt = state.join("worktrees/537ad2e5368d9d5f/wf-01a25197");
    let scratch = state.join("worktrees/scratch/01a25197");
    for d in ["src", "test", "scripts", "public"] {
        std::fs::create_dir_all(wt.join(d)).unwrap();
    }
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(
        wt.join("package.json"),
        r#"{"type":"module","scripts":{"start":"node src/server.js","test":"node --test","lint":"node scripts/lint.mjs","calc":"node src/cli.js"}}"#,
    )
    .unwrap();
    // The checkout tracks a `.gitignore`: ask 1's listing names it.
    for f in [
        ".gitignore",
        "src/ops.js",
        "src/engine.js",
        "src/server.js",
        "src/cli.js",
        "scripts/lint.mjs",
        "test/sort.test.js",
        "test/cli.test.js",
        "test/exact-strings.test.js",
        "SPEC.md",
        "README.md",
        "public/index.html",
    ] {
        std::fs::write(wt.join(f), "x\n").unwrap();
    }
    git(&wt, &["init", "-q", "-b", "main"]);
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-qm", "base"]);
    let base = git(&wt, &["rev-parse", "HEAD"]).trim().to_owned();
    // Tamma's copies of the run's check output, untracked in the worktree (asks 46-48, 55).
    std::fs::create_dir_all(wt.join(".run-output")).unwrap();
    for step in ["green-s4", "verify-s7"] {
        std::fs::write(
            wt.join(format!(
                ".run-output/cod-01a251fa-8e6b-76ed-95ae-db20a7ee83e9-{step}-test-output.txt"
            )),
            "ℹ tests 9\n",
        )
        .unwrap();
    }
    Layout {
        _env: env,
        _tmp: tmp,
        home,
        state,
        wt,
        scratch,
        base,
    }
}

/// The walk budget of every context here: the most a test may give.
const TEST_WALK_BUDGET: std::time::Duration = std::time::Duration::from_secs(600);

impl Layout {
    /// These tests check what a line is classified as, not how fast: the walks and git reads get
    /// time enough that a loaded test machine never changes the answer (#1008). The latency test
    /// times the classification against a bar far below the shipped deadline, so this does not
    /// change what it checks.
    pub fn ctx(&self, sandbox_verified: bool) -> MatchContext {
        MatchContext::for_run(&self.wt)
            .with_walk_budget(TEST_WALK_BUDGET)
            .with_cwd(&self.wt)
            .with_home_dir(&self.home)
            .with_state_root(&self.state)
            .with_scratch_root(&self.scratch)
            .with_test_commands(vec![
                vec!["npm".into(), "run".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ])
            .with_run_commits(vec![self.base.clone()])
            .with_sandbox_verified(sandbox_verified)
            .with_log_fallbacks(false)
    }

    pub fn line(&self, ask: &str) -> String {
        // Spelled with `/`: the asks hold it unquoted, where bash reads a `\` as an escape.
        ask.replace("{WT}", &self.wt.to_string_lossy().replace('\\', "/"))
            .replace("{BASE}", &self.base)
            .replace("{SHORT}", &self.base[..7])
    }

    pub fn classify_in(&self, ctx: &MatchContext, ask: &str) -> Classification {
        classify_call_with_map(
            shipped_matrix(),
            ctx,
            &ToolCall::Bash {
                command: self.line(ask),
            },
            CommandMap::builtin_ref(),
            &ShippedLevels,
        )
    }

    pub fn classify(&self, ask: &str, sandbox_verified: bool) -> Classification {
        self.classify_in(&self.ctx(sandbox_verified), ask)
    }
}

// --- Asks 20-69 of the full run ------------------------------------------------------------------
//
// The provider's turn knows the run's git settings (no diff or other program configured), as the
// live replay in `tamma-providers` (`gridcalc_v0154_tests`) gives it; the reads below need that.

impl Layout {
    pub fn git_ctx(&self, sandbox_verified: bool) -> MatchContext {
        self.ctx(sandbox_verified)
            .with_git_programs_off(true, true)
            .with_git_config_clean(true)
    }
}

/// Each loopback port in `line` (`localhost:N`, `127.0.0.1:N`), as the providers' listener
/// check places it: the server this line starts there, or nothing listening at all.
pub fn served_ports(line: &str) -> Vec<u16> {
    let mut ports = Vec::new();
    for host in ["localhost:", "127.0.0.1:"] {
        for (at, _) in line.match_indices(host) {
            let digits: String = line[at + host.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if let Ok(p) = digits.parse::<u16>() {
                if !ports.contains(&p) {
                    ports.push(p);
                }
            }
        }
    }
    ports
}

/// The 69 asks of gridcalc v0.1.54, in order.
pub fn all_69() -> Vec<(u8, &'static str)> {
    vec![
        (1, asks::ASK1),
        (2, asks::ASK2),
        (3, asks::ASK3),
        (4, asks::ASK4),
        (5, asks::ASK5),
        (6, asks::ASK6),
        (7, asks::ASK7),
        (8, asks::ASK8),
        (9, asks::ASK9),
        (10, asks::ASK10),
        (11, asks::ASK11),
        (12, asks::ASK12),
        (13, asks::ASK13),
        (14, asks::ASK14),
        (15, asks::ASK15),
        (16, asks::ASK16),
        (17, asks::ASK17),
        (18, asks::ASK18),
        (19, asks::ASK19),
        (20, more::ASK20),
        (21, more::ASK21),
        (22, more::ASK22),
        (23, more::ASK23),
        (24, more::ASK24),
        (25, more::ASK25),
        (26, more::ASK26),
        (27, more::ASK27),
        (28, more::ASK28),
        (29, more::ASK29),
        (30, more::ASK30),
        (31, more::ASK31),
        (32, more::ASK32),
        (33, more::ASK33),
        (34, more::ASK34),
        (35, more::ASK35),
        (36, more::ASK36),
        (37, more::ASK37),
        (38, more::ASK38),
        (39, more::ASK39),
        (40, more::ASK40),
        (41, more::ASK41),
        (42, more::ASK42),
        (43, more::ASK43),
        (44, more::ASK44),
        (45, more::ASK45),
        (46, more::ASK46),
        (47, more::ASK47),
        (48, more::ASK48),
        (49, more::ASK49),
        (50, more::ASK50),
        (51, more::ASK51),
        (52, more::ASK52),
        (53, more::ASK53),
        (54, more::ASK54),
        (55, more::ASK55),
        (56, more::ASK56),
        (57, more::ASK57),
        (58, more::ASK58),
        (59, more::ASK59),
        (60, more::ASK60),
        (61, more::ASK61),
        (62, more::ASK62),
        (63, more::ASK63),
        (64, more::ASK64),
        (65, more::ASK65),
        (66, more::ASK66),
        (67, more::ASK67),
        (68, more::ASK68),
        (69, more::ASK69),
    ]
}

impl Layout {
    /// The context the live turn gives the line: the run's settings read, and each loopback
    /// port it requests placed by the listener check.
    pub fn live_ctx(&self, line: &str) -> MatchContext {
        let targets: Vec<RunListenerTarget> = served_ports(line)
            .into_iter()
            .flat_map(|p| {
                [
                    RunListenerTarget::Localhost(p),
                    RunListenerTarget::V4(std::net::Ipv4Addr::LOCALHOST, p),
                ]
            })
            .collect();
        self.git_ctx(true)
            .with_local_service_targets(
                targets
                    .iter()
                    .map(|t| (*t, LocalServiceClass::Run))
                    .collect::<Vec<_>>(),
            )
            .with_run_listeners(targets)
    }
}
