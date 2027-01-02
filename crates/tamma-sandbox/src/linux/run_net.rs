//! A turn's own network at the full level ([`crate::LocalServerReach::Private`]).
//!
//! Every bwrap spawn gets new namespaces, its network included, so on its own a server one
//! command starts can't be reached from the next command. A turn's network fixes that:
//!
//! - **Holder.** [`RunNetwork::start`] runs `bwrap --unshare-user --unshare-net` around the
//!   probe in its `net-hold` mode. bwrap makes a user namespace that maps this user to itself
//!   and a network namespace with its own `lo` (bwrap brings it up), and the probe only prints
//!   its pid and waits for its stdin to close. Using bwrap, not `unshare(2)`, keeps this working
//!   where AppArmor lets only bwrap make user namespaces (Ubuntu 24.04's default).
//! - **Join.** A command whose policy names the network ([`crate::PolicyBuilder::run_network`])
//!   starts as the probe in its `net-join` mode, unconfined and single-threaded: it opens the
//!   holder's user and network namespaces, checks they are the ones recorded (a reused pid
//!   fails), joins both (`setns`), then execs bwrap with `--unshare-all --share-net`. bwrap's
//!   new namespaces nest inside the holder's user namespace, its network is the holder's, and
//!   the confined probe's checks run as for any spawn: every namespace still differs from the
//!   host's, and the host's loopback (the sentinel) stays out of reach.
//!
//! The network lasts while the [`RunNetwork`] lives: the holder ends when its stdin closes, which
//! happens when the [`RunNetwork`] drops and when Tamma exits or is killed (only Tamma holds the
//! other end). Not `--die-with-parent`: that ends bwrap when the *thread* that started it exits,
//! and a turn starts its network on whichever worker thread is running it.
//!
//! A server detached with `&` still ends with its own command: each command keeps its own pid
//! namespace, and the kernel ends every process in it when its first process exits. A command
//! the agent runs in the background (which keeps running) keeps its server up.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tamma_core::process::Cmd;

use crate::backend::Unavailable;
use crate::probe::{EXIT_EXEC_FAILED, EXIT_USAGE, MARKER, VERSION};

/// How long a new holder has to name itself before the turn goes without its network.
const HOLDER_START_TIMEOUT: Duration = Duration::from_secs(10);

/// The probe mode a turn's network holder runs in.
pub const HOLD: &str = "net-hold";
/// The probe mode that holds a private network namespace and bridges `127.0.0.1:<port>` inside it
/// to a host-side Unix socket (for sandboxed dependency installs).
pub const PROXY: &str = "net-proxy";
/// The probe mode that joins a turn's network, then runs the rest of its arguments.
pub const JOIN: &str = "net-join";
/// Maximum simultaneous TCP connections relayed by `net-proxy`.
const MAX_BRIDGE_CONNS: usize = 128;

/// Which turn network a command joins: the holder's pid and the inode numbers of its user and
/// network namespaces, so a pid reused by another process is never joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunNetworkId {
    pub pid: u32,
    pub user_ns: u64,
    pub net_ns: u64,
}

impl RunNetworkId {
    /// The holder's namespaces as they are now, if its pid still has them.
    fn open(&self) -> Option<(std::fs::File, std::fs::File)> {
        let open = |kind: &str, want: u64| {
            let file = std::fs::File::open(format!("/proc/{}/ns/{kind}", self.pid)).ok()?;
            (file.metadata().ok()?.ino() == want).then_some(file)
        };
        Some((open("user", self.user_ns)?, open("net", self.net_ns)?))
    }

    /// Whether the holder still runs with the namespaces recorded here.
    pub fn is_running(&self) -> bool {
        self.open().is_some()
    }
}

/// A turn's network: its holder runs until this is dropped.
#[derive(Debug)]
pub struct RunNetwork {
    id: RunNetworkId,
    holder: std::process::Child,
}

impl RunNetwork {
    /// Starts the holder with `probe` (the sandbox's trusted probe binary).
    pub(crate) fn start(probe: &Path) -> Result<Self, Unavailable> {
        let bwrap = super::trusted_bwrap(Path::new(super::BWRAP_PATH))?;
        let mut cmd = Cmd::new(bwrap);
        cmd.act_as("shell.run.sandboxed");
        cmd.args(["--unshare-user", "--unshare-net"])
            .args(["--new-session", "--ro-bind", "/", "/", "--"])
            .arg(probe)
            .args([MARKER, VERSION, HOLD])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut holder = cmd.spawn().map_err(|_| Unavailable::SpawnFailed)?;
        match Self::identify(&mut holder, HOLDER_START_TIMEOUT) {
            Some(id) => Ok(Self { id, holder }),
            None => {
                let _ = holder.kill();
                let _ = holder.wait();
                Err(Unavailable::SpawnFailed)
            }
        }
    }

    /// Starts a private network namespace holder running the TCP-to-Unix proxy bridge to
    /// `unix_sock`, returning the [`RunNetwork`] handle and the loopback port listening inside
    /// the private namespace.
    pub(crate) fn start_proxy_bridge(
        probe: &Path,
        unix_sock: &Path,
    ) -> Result<(Self, u16), Unavailable> {
        if !unix_sock.is_absolute() {
            return Err(Unavailable::PolicyInvalid);
        }
        let meta = std::fs::symlink_metadata(unix_sock).map_err(|_| Unavailable::PolicyInvalid)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
            return Err(Unavailable::PolicyInvalid);
        }
        let bwrap = super::trusted_bwrap(Path::new(super::BWRAP_PATH))?;
        let mut cmd = Cmd::new(bwrap);
        cmd.act_as("shell.run.sandboxed");
        cmd.args(["--unshare-user", "--unshare-net", "--new-session"])
            .args(["--ro-bind", "/", "/"])
            .arg("--bind")
            .arg(unix_sock)
            .arg(unix_sock)
            .arg("--")
            .arg(probe)
            .args([MARKER, VERSION, PROXY])
            .arg(unix_sock)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut holder = cmd.spawn().map_err(|_| Unavailable::SpawnFailed)?;
        match Self::identify_with_port(&mut holder, HOLDER_START_TIMEOUT) {
            Some((id, port)) => Ok((Self { id, holder }, port)),
            None => {
                let _ = holder.kill();
                let _ = holder.wait();
                Err(Unavailable::SpawnFailed)
            }
        }
    }

    /// Reads `<pid> <port>` from a `net-proxy` holder and validates its pid and namespaces.
    fn identify_with_port(
        holder: &mut std::process::Child,
        timeout: Duration,
    ) -> Option<(RunNetworkId, u16)> {
        let stdout = holder.stdout.take()?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut line = String::new();
            let read = BufReader::new(stdout.take(64)).read_line(&mut line);
            let _ = tx.send(read.map(|_| line));
        });
        let line = rx.recv_timeout(timeout).ok()?.ok()?;
        let mut parts = line.split_whitespace();
        let pid: u32 = parts.next()?.parse().ok()?;
        let port: u16 = parts.next()?.parse().ok()?;
        if port == 0 || parts.next().is_some() {
            return None;
        }
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let parent = status
            .lines()
            .find_map(|l| l.strip_prefix("PPid:"))
            .and_then(|p| p.trim().parse::<u32>().ok())?;
        let ino = |path: String| std::fs::metadata(path).ok().map(|m| m.ino());
        let id = RunNetworkId {
            pid,
            user_ns: ino(format!("/proc/{pid}/ns/user"))?,
            net_ns: ino(format!("/proc/{pid}/ns/net"))?,
        };
        let own_net = ino("/proc/self/ns/net".to_owned())?;
        (parent == holder.id() && id.net_ns != own_net).then_some((id, port))
    }

    /// The holder's pid (its first line, within `timeout`) and namespaces, checked: its parent
    /// is the bwrap just started, and its network is not this process's. A holder that stays
    /// silent is given up on, so a turn never waits on it.
    fn identify(holder: &mut std::process::Child, timeout: Duration) -> Option<RunNetworkId> {
        let stdout = holder.stdout.take()?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        // Ends when the line arrives or the holder is stopped (its output then closes).
        std::thread::spawn(move || {
            let mut line = String::new();
            let read = BufReader::new(stdout.take(32)).read_line(&mut line);
            let _ = tx.send(read.map(|_| line));
        });
        let line = rx.recv_timeout(timeout).ok()?.ok()?;
        let pid: u32 = line.trim().parse().ok()?;
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let parent = status
            .lines()
            .find_map(|l| l.strip_prefix("PPid:"))
            .and_then(|p| p.trim().parse::<u32>().ok())?;
        let ino = |path: String| std::fs::metadata(path).ok().map(|m| m.ino());
        let id = RunNetworkId {
            pid,
            user_ns: ino(format!("/proc/{pid}/ns/user"))?,
            net_ns: ino(format!("/proc/{pid}/ns/net"))?,
        };
        let own_net = ino("/proc/self/ns/net".to_owned())?;
        (parent == holder.id() && id.net_ns != own_net).then_some(id)
    }

    pub fn id(&self) -> RunNetworkId {
        self.id
    }
}

impl Drop for RunNetwork {
    fn drop(&mut self) {
        // Tamma's own holder process, not an agent act. Closing its stdin ends the probe
        // (`hold_main` returns at end of input), and bwrap exits once its only child has, so the
        // network is gone when `wait` returns.
        drop(self.holder.stdin.take());
        let _ = self.holder.wait();
    }
}

/// The probe's `net-hold` mode: prints its pid, then waits until its stdin closes.
pub(crate) fn hold_main() -> i32 {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{}", std::process::id()).is_err() || out.flush().is_err() {
        return EXIT_USAGE;
    }
    drop(out);
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
    0
}

/// The probe's `net-proxy` mode: `<unix_sock>`. Binds `127.0.0.1:0` inside its private network
/// namespace, prints `<pid> <port>`, and relays each accepted TCP stream to `<unix_sock>` until
/// stdin closes (when [`RunNetwork`] drops).
pub(crate) fn proxy_bridge_main(args: &[OsString]) -> i32 {
    use std::io::Write as _;
    let [sock_arg] = args else {
        return EXIT_USAGE;
    };
    let sock_path = PathBuf::from(sock_arg);
    if !sock_path.is_absolute() {
        return EXIT_USAGE;
    }
    let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) else {
        return EXIT_EXEC_FAILED;
    };
    let Ok(addr) = listener.local_addr() else {
        return EXIT_EXEC_FAILED;
    };
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{} {}", std::process::id(), addr.port()).is_err() || out.flush().is_err() {
        return EXIT_USAGE;
    }
    drop(out);

    // Exit cleanly as soon as the daemon drops `RunNetwork` (closing stdin).
    std::thread::spawn(|| {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        std::process::exit(0);
    });

    let active = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        let Ok(tcp) = incoming else {
            break;
        };
        if active.fetch_add(1, Ordering::AcqRel) >= MAX_BRIDGE_CONNS {
            active.fetch_sub(1, Ordering::AcqRel);
            drop(tcp);
            continue;
        }
        let sock = sock_path.clone();
        let active_for_thread = Arc::clone(&active);
        if std::thread::Builder::new()
            .name("tamma-net-proxy".into())
            .spawn(move || {
                relay_tcp_to_unix(tcp, &sock);
                active_for_thread.fetch_sub(1, Ordering::AcqRel);
            })
            .is_err()
        {
            active.fetch_sub(1, Ordering::AcqRel);
        }
    }
    0
}

fn relay_tcp_to_unix(mut tcp: TcpStream, sock_path: &Path) {
    let _ = tcp.set_nodelay(true);
    let Ok(mut unix) = UnixStream::connect(sock_path) else {
        return;
    };
    let (Ok(mut tcp_r), Ok(mut unix_w)) = (tcp.try_clone(), unix.try_clone()) else {
        return;
    };
    let t = std::thread::spawn(move || {
        let _ = std::io::copy(&mut tcp_r, &mut unix_w);
        let _ = unix_w.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut unix, &mut tcp);
    let _ = tcp.shutdown(Shutdown::Write);
    let _ = t.join();
}

/// The probe's `net-join` mode: `<pid> <user ns> <net ns> -- <program> <args>...`. Joins the
/// holder's user and network namespaces, then execs the program (bwrap). Returns only on
/// failure, and then nothing ran.
pub(crate) fn join_main(args: &[OsString]) -> i32 {
    let num = |a: &OsString| a.to_str().and_then(|s| s.parse::<u64>().ok());
    let [pid, user_ns, net_ns, sep, program, rest @ ..] = args else {
        return EXIT_USAGE;
    };
    let (Some(pid), Some(user_ns), Some(net_ns)) = (num(pid), num(user_ns), num(net_ns)) else {
        return EXIT_USAGE;
    };
    let Ok(pid) = u32::try_from(pid) else {
        return EXIT_USAGE;
    };
    if sep != "--" {
        return EXIT_USAGE;
    }
    let id = RunNetworkId {
        pid,
        user_ns,
        net_ns,
    };
    let Some((user, net)) = id.open() else {
        return EXIT_EXEC_FAILED;
    };
    use nix::sched::{setns, CloneFlags};
    // The user namespace first: it gives the rights the network join needs. Both rights are
    // dropped again when bwrap starts (this user is not root in the holder's namespace).
    if setns(&user, CloneFlags::CLONE_NEWUSER).is_err()
        || setns(&net, CloneFlags::CLONE_NEWNET).is_err()
    {
        return EXIT_EXEC_FAILED;
    }
    drop((user, net));
    let _err = Cmd::new(program).args(rest).exec();
    EXIT_EXEC_FAILED
}

/// The probe arguments that run `program args` inside the turn network `id`.
pub(crate) fn join_args(id: RunNetworkId) -> Vec<OsString> {
    [
        MARKER.to_owned(),
        VERSION.to_owned(),
        JOIN.to_owned(),
        id.pid.to_string(),
        id.user_ns.to_string(),
        id.net_ns.to_string(),
        "--".to_owned(),
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_join_never_runs_its_program_with_bad_arguments_or_a_gone_holder() {
        let s = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        for bad in [
            s(&[]),
            s(&["1", "2", "3", "/bin/true"]),
            s(&["x", "2", "3", "--", "/bin/true"]),
            s(&["1", "2", "3", "-", "/bin/true"]),
            s(&["99999999999", "2", "3", "--", "/bin/true"]),
        ] {
            assert_eq!(join_main(&bad), EXIT_USAGE, "{bad:?}");
        }
        // A pid whose namespaces are not the recorded ones (this process, wrong inodes).
        let me = std::process::id().to_string();
        assert_eq!(
            join_main(&s(&[&me, "1", "2", "--", "/bin/true"])),
            EXIT_EXEC_FAILED
        );
        assert!(!RunNetworkId {
            pid: std::process::id(),
            user_ns: 1,
            net_ns: 2
        }
        .is_running());
    }

    /// A holder is used only once it names its own pid, as the bwrap just started's child,
    /// in another network: anything else is stopped and the turn gets no network.
    #[test]
    fn a_holder_that_does_not_identify_itself_is_refused() {
        let me = std::process::id();
        for script in [
            "exit 0".to_owned(),
            "echo not-a-pid; cat".to_owned(),
            "echo 1; cat".to_owned(),
            format!("echo {me}; cat"),
            // Not its child.
            "echo $$; cat".to_owned(),
            // Its child, but in this process's network.
            "sleep 5 & echo $!; cat".to_owned(),
            // Silent: never names itself.
            "cat".to_owned(),
        ] {
            let mut cmd = Cmd::new("/bin/sh");
            cmd.args(["-c", &script])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .process_group(0);
            let mut child = cmd.spawn().unwrap();
            let started = std::time::Instant::now();
            assert_eq!(
                RunNetwork::identify(&mut child, Duration::from_millis(500)),
                None,
                "{script}"
            );
            assert!(started.elapsed() < Duration::from_secs(5), "{script}");
            // The whole group: `sleep` outlives a shell that is killed alone.
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(child.id() as i32),
                nix::sys::signal::Signal::SIGKILL,
            );
            drop(child.stdin.take());
            child.wait().unwrap();
        }
        // bwrap around a program that is not the holder: refused, and nothing is left running.
        if super::super::trusted_bwrap(Path::new(super::super::BWRAP_PATH)).is_ok() {
            assert_eq!(
                RunNetwork::start(Path::new("/bin/true")).map(|n| n.id()),
                Err(Unavailable::SpawnFailed)
            );
        }
    }

    #[test]
    fn join_args_put_the_network_before_the_program() {
        let id = RunNetworkId {
            pid: 7,
            user_ns: 8,
            net_ns: 9,
        };
        let a = join_args(id);
        assert_eq!(
            a,
            [MARKER, VERSION, JOIN, "7", "8", "9", "--"]
                .iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
        );
    }
}
