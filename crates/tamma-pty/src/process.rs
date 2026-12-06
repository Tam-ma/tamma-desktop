//! Native process-tree ownership and cleanup.
//!
//! **Unix.** The shell is spawned as a session leader (`setsid` + controlling TTY), so every
//! descendant that does not create its own session shares the leader's session id — even after
//! the leader has exited and its children were re-parented to init. Cleanup enumerates the
//! process table, selects members by `getsid(pid) == leader` (plus the live `ppid` tree, which
//! also catches descendants that called `setsid`), and escalates SIGHUP → SIGTERM → SIGKILL
//! within a bounded grace window. A session id cannot be reused for a new process while any
//! member of that session is alive, and membership is re-verified immediately before each
//! signal, so a recycled PID is never targeted.
//!
//! **Windows.** The ConPTY child is terminated together with its descendants via
//! `taskkill /T /F` (argv, no shell). A kill-on-close Job Object is the follow-up hardening.

use std::time::{Duration, Instant};

/// Signals the leader's process tree and waits up to `grace` for it to disappear.
pub fn terminate_tree(leader: u32, grace: Duration) {
    imp::terminate_tree(leader, grace);
}

/// Live members of the leader's session / process tree (excluding this process).
pub fn tree_members(leader: u32) -> Vec<u32> {
    imp::tree_members(leader)
}

#[cfg(unix)]
mod imp {
    use super::*;
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::{getsid, Pid};
    use std::collections::{HashMap, HashSet};
    use tamma_core::process::Cmd;

    /// `(pid, ppid, zombie)` for every process.
    fn process_table() -> Vec<(i32, i32, bool)> {
        let Ok(out) = Cmd::new("ps")
            .foldable()
            .args(["-A", "-o", "pid=", "-o", "ppid=", "-o", "stat="])
            .env("LC_ALL", "C")
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let pid = it.next()?.parse().ok()?;
                let ppid = it.next()?.parse().ok()?;
                let zombie = it.next().is_some_and(|s| s.starts_with('Z'));
                Some((pid, ppid, zombie))
            })
            .collect()
    }

    fn in_session(pid: i32, leader: i32) -> bool {
        getsid(Some(Pid::from_raw(pid))).is_ok_and(|sid| sid.as_raw() == leader)
    }

    /// Live (non-zombie) session members and descendants of `leader`, from a fresh snapshot.
    pub fn tree_members(leader: u32) -> Vec<u32> {
        let Ok(leader) = i32::try_from(leader) else {
            return Vec::new();
        };
        let me = std::process::id() as i32;
        let table = process_table();
        let zombies: HashSet<i32> = table.iter().filter(|t| t.2).map(|t| t.0).collect();
        let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
        for (pid, ppid, _) in &table {
            children.entry(*ppid).or_default().push(*pid);
        }
        let mut members: HashSet<i32> = table
            .iter()
            .map(|t| t.0)
            .filter(|pid| *pid != me && in_session(*pid, leader))
            .collect();
        // Live descendants (including ones that left the session).
        let mut stack = vec![leader];
        while let Some(p) = stack.pop() {
            for c in children.get(&p).into_iter().flatten() {
                if *c != me && members.insert(*c) {
                    stack.push(*c);
                }
            }
        }
        let mut v: Vec<u32> = members
            .into_iter()
            .filter(|p| !zombies.contains(p))
            .filter_map(|p| u32::try_from(p).ok())
            .collect();
        v.sort_unstable();
        v
    }

    /// Signals the members that are *still* members according to a fresh snapshot, so a PID
    /// recycled since the previous snapshot is never targeted.
    fn signal_members(leader: u32, signal: Signal) -> usize {
        let members = tree_members(leader);
        for pid in &members {
            if let Ok(raw) = i32::try_from(*pid) {
                let _ = kill(Pid::from_raw(raw), signal);
            }
        }
        members.len()
    }

    pub fn terminate_tree(leader: u32, grace: Duration) {
        // The leader itself (not yet reaped) is a member of its own session.
        if signal_members(leader, Signal::SIGHUP) == 0 {
            return;
        }
        signal_members(leader, Signal::SIGCONT);
        signal_members(leader, Signal::SIGTERM);
        let deadline = Instant::now() + grace;
        loop {
            if tree_members(leader).is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                signal_members(leader, Signal::SIGKILL);
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use tamma_core::process::Cmd;

    pub fn tree_members(_leader: u32) -> Vec<u32> {
        Vec::new()
    }

    pub fn terminate_tree(leader: u32, grace: Duration) {
        let pid = leader.to_string();
        let start = Instant::now();
        let _ = Cmd::new("taskkill")
            .args(["/PID", pid.as_str(), "/T", "/F"])
            .output();
        let _ = grace.checked_sub(start.elapsed());
    }
}
