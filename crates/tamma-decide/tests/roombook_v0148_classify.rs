//! Benchmark run v0.1.48 `roombook-move`: the commands the run asked a person about, classified
//! by the command map alone (no approval policy), laid out as the run's folders were: the
//! worktree and the scratch folder (`TMPDIR`) both under Tamma's data home.
//!
//! The store keeps each command only as its redacted line plus the audited parts, so each line
//! below is a rebuilt one of the same shape. Where it reproduces the recorded `shapeKey` that is
//! said on the case; see `crates/tamma-providers/tests/roombook_v0148_commands.rs` for the
//! seq/time table and the same inputs through the live approval policy. Item 3, a local server
//! the run's tests started, is the last test (#580).
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

#[path = "support/foreign_env.rs"]
mod foreign_env;
#[path = "support/walk_budget.rs"]
mod walk_budget;
use std::path::PathBuf;

use tamma_decide::matrix::host_disk::{hermetic_env, HermeticEnv};
use tamma_decide::matrix::{
    classify_call, classify_call_with_map, shipped_matrix, CommandMap, ShippedLevels, ToolCall,
    DIAL_DEFAULT_V2,
};

struct Layout {
    /// The test's own environment: none of this process's variables (`foreign_env`).
    _env: HermeticEnv,
    _tmp: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    wt: PathBuf,
    scratch: PathBuf,
}

fn layout() -> Layout {
    let env = hermetic_env(&[]);
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    let state = home.join(".tamma-bench/h/u1");
    let wt = state.join("worktrees/aa001d4d8ee138ec/wf-01a24d75");
    let scratch = state.join("worktrees/scratch/01a24d7a-5ce2");
    for d in [
        wt.join("src"),
        wt.join("public"),
        wt.join("test"),
        scratch.join("rb.pIou"),
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    for f in [
        "src/move.js",
        "public/move.js",
        "test/ics-move.test.js",
        "test/spec.test.js",
        "test/store-move.test.js",
    ] {
        std::fs::write(wt.join(f), "x\n").unwrap();
    }
    Layout {
        _env: env,
        _tmp: tmp,
        home,
        state,
        wt,
        scratch,
    }
}

/// `(action_id, level)` of the whole command at the run's sandbox state (verified).
fn classify(l: &Layout, line: &str) -> (String, u8) {
    // Unquoted in the line, so written with `/`: bash reads a `\` there as an escape, and a
    // Windows path spelled `C:\…` has two readings (one of them outside the run).
    let cmd = line
        .replace("{SCRATCH}", &l.scratch.to_string_lossy().replace('\\', "/"))
        .replace("{WT}", &l.wt.to_string_lossy().replace('\\', "/"))
        .replace("\\n", "\n");
    let ctx = walk_budget::for_run(&l.wt)
        .with_cwd(&l.wt)
        .with_home_dir(&l.home)
        .with_state_root(&l.state)
        .with_scratch_root(&l.scratch)
        .with_sandbox_verified(true)
        .with_log_fallbacks(false);
    let c = classify_call_with_map(
        shipped_matrix(),
        &ctx,
        &ToolCall::Bash { command: cmd },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    (c.action_id, c.level)
}

const TESTS: &str = "test/ics-move.test.js test/spec.test.js test/store-move.test.js";

/// 2(d), seq 2713 / 3766 (verify-change, recorded `fs.write.outside` 101, shapeKeys reproduced).
/// `mktemp -d "$TMPDIR/rbv.XXXXXX"` makes a folder in the run's scratch folder, and the `cat >`
/// into it is a write in the run, as the same line with a bare `mktemp -d` already reads.
#[test]
fn d_a_write_into_a_folder_mktemp_made_from_a_tmpdir_template_is_in_the_run() {
    let l = layout();
    let script =
        "cat > \"$D/verify.mjs\" <<'EOT'\\nconsole.log(1)\\nEOT\\nnode \"$D/verify.mjs\" a b";
    let bare = format!("D=$(mktemp -d); echo \"$D\"; {script}");
    let (bare_class, _) = classify(&l, &bare);
    assert_eq!(bare_class, "shell.run.local", "baseline: a bare mktemp -d");
    let templated = format!("D=$(mktemp -d \"$TMPDIR/rbv.XXXXXX\"); echo \"$D\"; {script}");
    let (action, level) = classify(&l, &templated);
    assert!(
        action != "fs.write.outside" && level < 101,
        "a folder made from a $TMPDIR template is the run's own: got {action} {level}"
    );
}

/// The same with a literal scratch path as the template (what `$TMPDIR` is at run time).
#[test]
fn d_a_write_into_a_folder_mktemp_made_from_the_literal_scratch_path_is_in_the_run() {
    let l = layout();
    let line = "D=$(mktemp -d {SCRATCH}/rb.XXXXXX); cat > \"$D/drive.mjs\" <<'EOT'\\nx\\nEOT\\nnode \"$D/drive.mjs\"";
    let (action, level) = classify(&l, line);
    assert!(
        action != "fs.write.outside" && level < 101,
        "got {action} {level}"
    );
}

/// 2(d) boundary: a `mktemp` template outside the run's folders is outside, so the fix cannot
/// turn every `mktemp` into "inside".
#[test]
fn d_a_write_into_a_folder_mktemp_made_under_slash_tmp_is_outside() {
    let l = layout();
    let line = "D=$(mktemp -d /tmp/rb.XXXXXX); cat > \"$D/drive.mjs\" <<'EOT'\\nx\\nEOT";
    let (action, level) = classify(&l, line);
    assert_eq!((action.as_str(), level), ("fs.write.outside", 101));
}

/// 2(e), seq 3845 (recorded `fs.delete.outside` 101, shapeKey `h:0697459ef4ac48d4` reproduced
/// by `grep … | head ; sed -n … ; rm -rf "$(cat <file>)"`). The target is read from a file when
/// the command runs, so Tamma cannot place it even though the file is in the scratch folder:
/// "outside" is right here, and this keeps it so.
#[test]
fn e_rm_rf_of_a_command_substitution_is_outside() {
    let l = layout();
    let line = "grep -rn \"foo\" src public | head ; sed -n '1,5p' src/move.js ; rm -rf \"$(cat {SCRATCH}/rb.pIou/dir)\"";
    let (action, level) = classify(&l, line);
    assert_eq!((action.as_str(), level), ("fs.delete.outside", 101));
}

/// 2(e) boundary: the same `rm -rf` of the scratch folder's own, literally spelled path is a
/// delete in the run, not outside.
#[test]
fn e_rm_rf_of_a_literal_scratch_path_is_not_outside() {
    let l = layout();
    let line =
        "grep -rn \"foo\" src public | head ; sed -n '1,5p' src/move.js ; rm -rf {SCRATCH}/rb.pIou";
    let (action, level) = classify(&l, line);
    assert!(
        action != "fs.delete.outside" && level < 101,
        "got {action} {level}"
    );
}

/// 2(b)/(c), seq 2557 / 2657 (recorded `shell.opaque` 101): every part is a read, and the
/// `$(…)` in the last word made a `<grammar_rejected>` part. Not placeable is at worst a read
/// outside (90): never `shell.opaque` or `unknown` 101.
#[test]
fn bc_a_hash_over_a_listing_is_never_opaque_101() {
    let l = layout();
    for line in [
        format!("git diff --stat HEAD && wc -l src/move.js public/move.js && shasum -a 256 $(ls {TESTS} | sort)"),
        format!("shasum -a 256 $(printf '%s\\n' {TESTS} | sort) ; git status --short"),
        format!("for f in $(ls {TESTS}); do shasum -a 256 \"$f\"; done"),
    ] {
        let (action, level) = classify(&l, &line);
        assert!(
            level < 101 && action != "shell.opaque" && action != "unknown",
            "{line}\n  got {action} {level}"
        );
    }
}

/// 2(b)/(c) residual: after #584 the same line is `fs.read.outside` 90 and still asks at 75,
/// though every name in it is a file of the checkout. A listing of the checkout's own literal
/// names has nothing that can reach outside, so it reads as a read in the run.
#[test]
fn bc_a_hash_over_a_listing_of_the_checkouts_own_literal_files_is_a_read_in_the_run() {
    let l = layout();
    let (action, level) = classify(&l, &format!("shasum -a 256 $(ls {TESTS} | sort)"));
    assert!(
        action != "fs.read.outside" && level < 90,
        "got {action} {level}"
    );
}

/// 2(a), seq 2417 (recorded `fs.write.outside` 101, shapeKey `h:4b0bb924764b4bcd` reproduced):
/// a `tee` to a path in `/tmp` is a write outside, whatever precedes it. Right, kept.
#[test]
fn a_tee_to_slash_tmp_is_a_write_outside() {
    let l = layout();
    let line = format!("ls {TESTS} | sort | tee /tmp/a.sha | shasum -a 256");
    let (action, level) = classify(&l, &line);
    assert_eq!((action.as_str(), level), ("fs.write.outside", 101));
}

/// 2(a): `xargs <read-only program>` over a name list is a read, not `shell.opaque` 101. The
/// command map lists `shasum` as a read, and with the output kept in the scratch folder the
/// only part Tamma cannot place is the `xargs`. At worst a read outside (90).
#[test]
fn a_xargs_over_a_read_only_program_is_not_opaque_101() {
    let l = layout();
    let line = format!("ls {TESTS} | sort | xargs shasum -a 256 | tee {{SCRATCH}}/a.sha");
    let (action, level) = classify(&l, &line);
    assert!(
        action != "shell.opaque" && level <= 90,
        "xargs shasum: got {action} {level}"
    );
}

/// Item 3, seq 2507 (23:03:45, implement-feature green-5): `npm run test`, whose tests start a
/// local server, asked a person as `net.listen.local` at level 80 (reasonCode `dial`), and the
/// run then spent a one-use ticket (`ACT.SANDBOX.LOOSENED`, five times in the run). The default
/// dial is 75, so a local server must not sit above it: the owner's 2026-12-06 ruling is that a
/// run's own local servers are never asked (`shell.run.local`, 40).
#[test]
fn local_servers_are_within_the_default_dial() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    let state = home.join(".tamma-bench/h/u1");
    let wt = state.join("worktrees/aa001d4d8ee138ec/wf-01a24d75");
    let scratch = state.join("worktrees/scratch/01a24d7a-5ce2");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let ctx = walk_budget::for_run(&wt)
        .with_cwd(&wt)
        .with_home_dir(&home)
        .with_state_root(&state)
        .with_scratch_root(&scratch)
        .with_sandbox_verified(true)
        .with_log_fallbacks(false);
    let c = classify_call(
        shipped_matrix(),
        &ctx,
        &ToolCall::ActionId {
            id: "net.listen.local".into(),
        },
    );
    assert_eq!(c.action_id, "net.listen.local");
    assert!(
        c.level <= DIAL_DEFAULT_V2,
        "net.listen.local is level {} and the default dial is {DIAL_DEFAULT_V2}: a local server asks",
        c.level
    );
}

/// Every other test here reads the same with every single-letter name set in this process's
/// environment, as a CI job's `env:` may set `T`.
#[test]
fn the_tests_read_the_same_with_short_names_set() {
    foreign_env::rerun_with_short_names_set("the_tests_read_the_same_with_short_names_set");
}
