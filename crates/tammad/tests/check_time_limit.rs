//! A check stopped at its time limit takes every program it started with it, on every system:
//! the runner the daemon builds (`daemon.rs`) with a test process that starts another one.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use tamma_workflows::ports::{CommandRunner, ProcessRunner};

#[test]
fn a_check_stopped_at_its_limit_leaves_no_process_behind() {
    let dir = tempfile::tempdir().unwrap();
    // The child writes a mark every 50 ms and ends by itself after 30 s, whatever happens here.
    std::fs::write(
        dir.path().join("child.js"),
        "const fs = require('node:fs'); let n = 0; setInterval(() => fs.writeFileSync('beat', String(++n)), 50); setTimeout(() => process.exit(), 30000);",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("parent.js"),
        "require('node:child_process').spawn(process.execPath, ['child.js'], { stdio: 'inherit' }); console.log('started'); setTimeout(() => {}, 30000);",
    )
    .unwrap();
    let runner = ProcessRunner {
        terminate_tree: Some(tamma_pty::process::terminate_tree),
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
        confine_with: None,
    };
    let started = Instant::now();
    let out = runner.run(
        dir.path(),
        &["node".into(), "parent.js".into()],
        Duration::from_secs(8),
    );
    assert!(out.timed_out, "{out:?}");
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(
        out.output_tail.contains("started"),
        "what it printed before the stop is kept: {out:?}"
    );
    let beat = || std::fs::read_to_string(dir.path().join("beat")).unwrap();
    let last = beat();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(last, beat(), "the child still runs");
}
