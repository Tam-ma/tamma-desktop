//! PR #675 review: what the v0.1.61 command-map and matcher changes must still ask.
//!
//! Each case was let through by a first cut of the v0.1.60 gridcalc fixes: a shell option after
//! the script (`sh FILE -n` runs FILE), a `+` shell option taken for a script, a planted `npm`
//! that `npm exec --offline --` trusted, a `test` whose operand took the next option as its
//! value (an oracle on files outside the project), and environment names a loader, runtime or
//! tool reads. Next to each, the same shape that stays a read.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/gridcalc_v0154.rs"]
mod gridcalc;
use gridcalc::{layout, Layout};
use tamma_decide::matrix::command_map::UNTRUSTED_PATH;
use tamma_decide::matrix::Classification;

fn parts(c: &Classification) -> Vec<String> {
    c.part_decisions
        .iter()
        .map(|p| format!("{}:{}={}({})", p.command, p.action_id, p.level, p.reason))
        .collect()
}

/// A checkout with a script in it, and a file literally named `+e`.
fn checkout() -> Layout {
    let l = layout();
    std::fs::write(l.wt.join("scripts/check.sh"), "echo ok\n").unwrap();
    std::fs::write(l.wt.join("scripts/x.sh"), "echo ok\n").unwrap();
    std::fs::write(l.wt.join("+e"), "echo ok\n").unwrap();
    l
}

fn wrong(l: &Layout, lines: &[&str], ask: bool) -> Vec<String> {
    lines
        .iter()
        .filter_map(|line| {
            let c = l.classify(line, true);
            let asked = c.level > 75;
            (asked != ask).then(|| format!("{line}: {} {} {:?}", c.action_id, c.level, parts(&c)))
        })
        .collect()
}

/// `sh FILE -n` runs FILE (`-n` is its first argument): never the syntax check `sh -n FILE`
/// is. A script in the checkout is a local run, as with no argument; one outside asks.
#[test]
fn a_shell_option_after_the_script_is_no_syntax_check() {
    let l = checkout();
    // Scripts are read by their body (#1100): one that writes, so running it is never the
    // read a syntax check is.
    std::fs::write(l.wt.join("scripts/check.sh"), "touch built.txt\n").unwrap();
    for sh in ["sh", "bash", "zsh", "dash"] {
        let c = l.classify(&format!("{sh} scripts/check.sh -n"), true);
        let run = l.classify(&format!("{sh} scripts/check.sh"), true);
        assert!(!c.action_id.starts_with("fs.read"), "{sh}: {:?}", parts(&c));
        assert_eq!(c.action_id, run.action_id, "{sh}: {:?}", parts(&c));
    }
    let w = wrong(&l, &["sh /tmp/evil.sh -n", "bash /tmp/evil.sh -n"], true);
    assert!(w.is_empty(), "{w:#?}");
    let w = wrong(
        &l,
        &["sh -n scripts/check.sh", "bash -n scripts/check.sh"],
        false,
    );
    assert!(w.is_empty(), "{w:#?}");
    let c = l.classify("sh -n scripts/check.sh", true);
    assert!(c.action_id.starts_with("fs.read"), "{:?}", parts(&c));
}

/// `+n` undoes `-n`: `sh -n +n` runs its stdin. Never a syntax check, however stdin comes.
#[test]
fn a_plus_option_after_n_is_no_syntax_check() {
    let l = checkout();
    for sh in ["sh", "bash", "zsh", "dash"] {
        for line in [
            format!("{sh} -n +n"),
            format!("{sh} -n +n < scripts/check.sh"),
            format!("cat scripts/check.sh | {sh} -n +n"),
        ] {
            let c = l.classify(&line, true);
            assert!(
                !c.action_id.starts_with("fs.read") && c.level > 1,
                "{line}: {} {} {:?}",
                c.action_id,
                c.level,
                parts(&c)
            );
            let w = wrong(&l, &[line.as_str()], true);
            assert!(w.is_empty(), "{w:#?}");
        }
    }
}

#[test]
fn a_plus_shell_option_is_no_script() {
    let l = checkout();
    let w = wrong(
        &l,
        &[
            "sh +e /tmp/outside.sh",
            "bash +x /tmp/outside.sh",
            "sh +e scripts/x.sh",
            "sh +e",
        ],
        true,
    );
    assert!(w.is_empty(), "{w:#?}");
}

#[test]
fn only_npm_itself_runs_npm_exec_offline() {
    let l = checkout();
    std::fs::write(l.wt.join("npm"), "#!/bin/sh\n").unwrap();
    let w = wrong(
        &l,
        &[
            "./npm exec --offline -- ls",
            "\"$TMPDIR/npm\" exec --offline -- ls",
            "/tmp/npm exec --offline -- ls",
        ],
        true,
    );
    assert!(w.is_empty(), "{w:#?}");
}

#[test]
fn a_test_operand_never_takes_an_option_or_a_path_outside() {
    let l = checkout();
    let w = wrong(
        &l,
        &[
            "test -n -ot /etc/hosts",
            "test -z -nt /etc/hosts",
            "test x -nt /etc/hosts",
            "test x -ot /etc/hosts",
            "test /etc/hosts -ef x",
            "test -f ~/.ssh/id_rsa",
            "test -a /etc/hosts",
            "test ! -a /etc/hosts",
            "[ -a /etc/hosts ]",
        ],
        true,
    );
    assert!(w.is_empty(), "{w:#?}");
    let w = wrong(
        &l,
        &["test -f package.json", "test -n abc", "test -d src"],
        false,
    );
    assert!(w.is_empty(), "{w:#?}");
}

#[test]
fn an_export_a_loader_runtime_or_tool_reads_is_no_read() {
    let l = checkout();
    let w = wrong(
        &l,
        &[
            "export GLIBC_TUNABLES=x",
            "export _JAVA_OPTIONS=x",
            "export XZ_OPT=-9",
            "export MALLOC_CONF=x",
            "export ELECTRON_RUN_AS_NODE=1",
            "export LOCALDOMAIN=x",
            "export NETRC=x",
            "export GZIP=-9",
            "export BZIP2=-9",
            "export EXINIT=x",
            "export VIMINIT=x",
            "export R_ENVIRON=x",
        ],
        true,
    );
    assert!(w.is_empty(), "{w:#?}");
}

/// A dependency's program is never read by its body or its name: a harmless `echo` or a test
/// runner's `#!` line in `node_modules`, `.venv` or `vendor/bundle` (at any depth) says nothing
/// of what runs next. A script that stands for nothing (only a `#!` line) is not read as the `:`
/// an empty script is. Each call keeps the file as written, never a read or a test run; the
/// router then puts it to the person (`local_run_tests`).
#[test]
fn a_dependency_s_program_or_an_empty_script_is_never_read() {
    let l = checkout();
    for (path, body) in [
        ("node_modules/.bin/echoer", "#!/bin/sh\necho ok\n"),
        (
            "node_modules/.bin/vitest",
            "#!/usr/bin/env node\nimport('../vitest/vitest.mjs')\n",
        ),
        (
            ".venv/bin/pytest",
            "#!/usr/bin/env python3\nimport pytest\n",
        ),
        ("vendor/bundle/ruby/bin/rake", "#!/bin/sh\necho ok\n"),
        ("packages/a/node_modules/.bin/tool", "#!/bin/sh\necho ok\n"),
        ("scripts/empty", "#!/bin/sh\n"),
    ] {
        let full = l.wt.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, body).unwrap();
    }
    for (i, (line, file)) in [
        ("./node_modules/.bin/echoer", "node_modules/.bin/echoer"),
        ("sh node_modules/.bin/echoer", "node_modules/.bin/echoer"),
        ("node_modules/.bin/vitest run", "node_modules/.bin/vitest"),
        (".venv/bin/pytest -q", ".venv/bin/pytest"),
        ("vendor/bundle/ruby/bin/rake", "vendor/bundle/ruby/bin/rake"),
        (
            "packages/a/node_modules/.bin/tool",
            "packages/a/node_modules/.bin/tool",
        ),
        ("./scripts/empty", "scripts/empty"),
        ("sh scripts/empty", "scripts/empty"),
    ]
    .into_iter()
    .enumerate()
    {
        let c = l.classify(line, true);
        let p = parts(&c);
        // Each part is the file as written (or the matcher's name for a path it cannot read),
        // never a command out of the body (`echo ok`, `:`).
        assert!(
            !p.is_empty()
                && p.iter()
                    .all(|t| t.contains(file) || t.starts_with(&format!("{UNTRUSTED_PATH}:"))),
            "case {i}: {p:?}"
        );
        assert!(!c.action_id.starts_with("fs.read"), "case {i}: {p:?}");
        assert_ne!(c.action_id, "test.run", "case {i}: {p:?}");
    }
}
