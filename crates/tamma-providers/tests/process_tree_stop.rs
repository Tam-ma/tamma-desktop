//! Cross-platform process-tree termination tests for AI harness child processes.
//!
//! Spawns real parent -> child -> grandchild process trees using this test binary itself
//! (`std::env::current_exe()`) so the exact same tests run on macOS, Linux, and Windows CI
//! without relying on external shells or AI CLIs.
#![allow(clippy::disallowed_types, clippy::zombie_processes)]

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use tamma_core::process::Cmd;
use tamma_providers::process_tree::{configure_command, ManagedChild};

const ROLE_ENV: &str = "TAMMA_PROCESS_TREE_TEST_ROLE";
const PID_FILE_ENV: &str = "TAMMA_PROCESS_TREE_TEST_PIDS";

fn main() {
    if let Ok(role) = std::env::var(ROLE_ENV) {
        run_child_role(&role);
        return;
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list") {
        if !args.iter().any(|a| a == "--ignored") {
            println!("process_tree_stop: test");
        }
        return;
    }

    stop_ends_parent_child_and_grandchild_within_10s();
    stop_ends_grandchild_even_after_intermediate_child_exits();
    normal_turn_exit_leaves_background_server_alive();
    #[cfg(unix)]
    stop_ends_detached_setsid_child();
    #[cfg(unix)]
    stop_ends_detached_setsid_child_after_graceful_parent_exit();
    stop_ends_in_group_child_after_graceful_parent_exit();

    println!("process_tree_stop: all tests passed");
}

fn append_pid(label: &str, pid: u32) {
    let path = std::env::var(PID_FILE_ENV).expect("pid file env");
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open pid file");
    writeln!(f, "{label}={pid}").expect("write pid");
    let _ = f.flush();
}

fn spawn_self(role: &str, pid_file: &str) -> std::process::Child {
    let exe = std::env::current_exe().expect("current_exe");
    Command::new(exe)
        .env(ROLE_ENV, role)
        .env(PID_FILE_ENV, pid_file)
        .spawn()
        .expect("spawn helper role")
}

fn run_child_role(role: &str) {
    let pid_file = std::env::var(PID_FILE_ENV).expect("pid file env");
    match role {
        "parent_tree" => {
            append_pid("parent", std::process::id());
            let _child = spawn_self("child_tree", &pid_file);
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        "child_tree" => {
            append_pid("child", std::process::id());
            let _grandchild = spawn_self("grandchild_sleep", &pid_file);
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        "parent_orphan_grandchild" => {
            append_pid("parent", std::process::id());
            let mut child = spawn_self("child_exit_after_grandchild", &pid_file);
            let _ = child.wait();
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        "child_exit_after_grandchild" => {
            append_pid("child", std::process::id());
            let _grandchild = spawn_self("grandchild_sleep", &pid_file);
            // Exit immediately, leaving grandchild orphaned inside the process group / Job Object.
            std::process::exit(0);
        }
        "parent_normal_exit_with_server" => {
            append_pid("parent", std::process::id());
            let _server = spawn_self("grandchild_sleep", &pid_file);
            // Give the server a moment to record its PID, then exit cleanly like a normal turn end.
            std::thread::sleep(Duration::from_millis(200));
            std::process::exit(0);
        }
        "parent_setsid_child" => {
            append_pid("parent", std::process::id());
            let _child = spawn_self("setsid_sleep", &pid_file);
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        "parent_setsid_then_exit" => {
            append_pid("parent", std::process::id());
            let _child = spawn_self("setsid_sleep", &pid_file);
            // Wait briefly for the test to snapshot descendants, then exit cleanly like a
            // harness responding to a protocol interrupt before `kill_tree()` runs.
            std::thread::sleep(Duration::from_millis(600));
            std::process::exit(0);
        }
        "setsid_sleep" => {
            #[cfg(unix)]
            {
                let _ = nix::unistd::setsid();
            }
            append_pid("setsid_child", std::process::id());
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        "grandchild_sleep" => {
            append_pid("grandchild", std::process::id());
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        other => panic!("unknown test role: {other}"),
    }
}

fn read_pids(path: &Path) -> Vec<(String, u32)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let (label, pid) = line.split_once('=')?;
            Some((label.to_owned(), pid.trim().parse().ok()?))
        })
        .collect()
}

fn wait_for_labels(path: &Path, expected: &[&str], timeout: Duration) -> Vec<(String, u32)> {
    let deadline = Instant::now() + timeout;
    loop {
        let entries = read_pids(path);
        if expected
            .iter()
            .all(|want| entries.iter().any(|(label, _)| label == want))
        {
            return entries;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {:?}, saw {:?}",
            expected,
            entries
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    let Ok(out) = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat="])
        .env("LC_ALL", "C")
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let stat = String::from_utf8_lossy(&out.stdout);
    let trimmed = stat.trim();
    !trimmed.is_empty() && !trimmed.starts_with('Z')
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    let Ok(out) = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    text.contains(&format!("\"{pid}\""))
}

#[cfg(unix)]
fn cleanup_pid(pid: u32) {
    if let Ok(raw) = i32::try_from(pid) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(raw),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

#[cfg(windows)]
fn cleanup_pid(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .output();
}

fn assert_all_dead_within(pids: &[(String, u32)], timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let alive: Vec<_> = pids
            .iter()
            .filter(|(_, pid)| is_pid_alive(*pid))
            .cloned()
            .collect();
        if alive.is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            for (_, pid) in &alive {
                cleanup_pid(*pid);
            }
            panic!("processes still alive after Stop ({timeout:?}): {alive:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn spawn_managed(role: &str, pid_file: &Path) -> ManagedChild {
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = Cmd::new(exe);
    configure_command(&mut cmd, false);
    cmd.env(ROLE_ENV, role).env(PID_FILE_ENV, pid_file);
    let child = cmd.spawn().expect("spawn managed child");
    ManagedChild::new(child).expect("wrap managed child")
}

fn stop_ends_parent_child_and_grandchild_within_10s() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("pids.txt");
    let mut managed = spawn_managed("parent_tree", &pid_file);

    let pids = wait_for_labels(
        &pid_file,
        &["parent", "child", "grandchild"],
        Duration::from_secs(10),
    );
    for (label, pid) in &pids {
        assert!(
            is_pid_alive(*pid),
            "{label} ({pid}) should be alive before Stop"
        );
    }

    let survivors = managed.kill_tree();
    assert!(
        survivors.is_empty(),
        "unexpected surviving pids: {survivors:?}"
    );
    assert_all_dead_within(&pids, Duration::from_secs(10));
    // Calling kill_tree() a second time is an idempotent no-op.
    assert!(managed.kill_tree().is_empty());
}

fn stop_ends_grandchild_even_after_intermediate_child_exits() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("pids.txt");
    let mut managed = spawn_managed("parent_orphan_grandchild", &pid_file);

    let pids = wait_for_labels(
        &pid_file,
        &["parent", "child", "grandchild"],
        Duration::from_secs(10),
    );
    let grandchild_pid = pids
        .iter()
        .find(|(l, _)| l == "grandchild")
        .expect("grandchild pid")
        .1;
    assert!(
        is_pid_alive(grandchild_pid),
        "grandchild should be alive before Stop"
    );

    let survivors = managed.kill_tree();
    assert!(
        survivors.is_empty(),
        "unexpected surviving pids: {survivors:?}"
    );
    assert_all_dead_within(&pids, Duration::from_secs(10));
    // Calling kill_tree() a second time is an idempotent no-op.
    assert!(managed.kill_tree().is_empty());
}

fn normal_turn_exit_leaves_background_server_alive() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("pids.txt");
    let mut managed = spawn_managed("parent_normal_exit_with_server", &pid_file);

    let pids = wait_for_labels(
        &pid_file,
        &["parent", "grandchild"],
        Duration::from_secs(10),
    );
    let server_pid = pids
        .iter()
        .find(|(l, _)| l == "grandchild")
        .expect("server pid")
        .1;

    assert!(
        managed.wait_for(Duration::from_secs(5)),
        "normal turn parent should exit cleanly"
    );
    // Drop without calling kill_tree() — simulating normal turn completion.
    drop(managed);

    std::thread::sleep(Duration::from_millis(200));
    let still_alive = is_pid_alive(server_pid);
    cleanup_pid(server_pid);
    assert!(
        still_alive,
        "normal turn end must NOT kill a background server meant to stay running"
    );
}

#[cfg(unix)]
fn stop_ends_detached_setsid_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("pids.txt");
    let mut managed = spawn_managed("parent_setsid_child", &pid_file);

    let pids = wait_for_labels(
        &pid_file,
        &["parent", "setsid_child"],
        Duration::from_secs(10),
    );
    let detached_pid = pids
        .iter()
        .find(|(l, _)| l == "setsid_child")
        .expect("setsid_child pid")
        .1;
    assert!(
        is_pid_alive(detached_pid),
        "setsid child should be alive before Stop"
    );

    let survivors = managed.kill_tree();
    assert!(
        survivors.is_empty(),
        "unexpected surviving pids: {survivors:?}"
    );
    assert_all_dead_within(&pids, Duration::from_secs(10));
    // Calling kill_tree() a second time is an idempotent no-op.
    assert!(managed.kill_tree().is_empty());
}

#[cfg(unix)]
fn stop_ends_detached_setsid_child_after_graceful_parent_exit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("pids.txt");
    let mut managed = spawn_managed("parent_setsid_then_exit", &pid_file);

    let pids = wait_for_labels(
        &pid_file,
        &["parent", "setsid_child"],
        Duration::from_secs(10),
    );
    let detached_pid = pids
        .iter()
        .find(|(l, _)| l == "setsid_child")
        .expect("setsid_child pid")
        .1;
    assert!(
        is_pid_alive(detached_pid),
        "setsid child should be alive before Stop"
    );

    // Snapshot while parent is still alive (as drivers do when Stop is requested),
    // then let parent exit cleanly (reparenting the setsid child), then run kill_tree().
    managed.snapshot_descendants();
    assert!(
        managed.wait_for(Duration::from_secs(5)),
        "parent should exit cleanly"
    );
    assert!(
        is_pid_alive(detached_pid),
        "setsid child should outlive parent until kill_tree()"
    );

    let survivors = managed.kill_tree();
    assert!(
        survivors.is_empty(),
        "unexpected surviving pids: {survivors:?}"
    );
    assert_all_dead_within(&pids, Duration::from_secs(10));
}

fn stop_ends_in_group_child_after_graceful_parent_exit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("pids.txt");
    let mut managed = spawn_managed("parent_normal_exit_with_server", &pid_file);

    let pids = wait_for_labels(
        &pid_file,
        &["parent", "grandchild"],
        Duration::from_secs(10),
    );
    let child_pid = pids
        .iter()
        .find(|(l, _)| l == "grandchild")
        .expect("in-group child pid")
        .1;

    managed.snapshot_descendants();
    assert!(
        managed.wait_for(Duration::from_secs(5)),
        "parent should exit cleanly"
    );
    let survivors = managed.cleanup_descendants();
    assert!(
        survivors.is_empty(),
        "unexpected surviving pids: {survivors:?}"
    );
    assert_all_dead_within(&[("grandchild".into(), child_pid)], Duration::from_secs(10));
}
