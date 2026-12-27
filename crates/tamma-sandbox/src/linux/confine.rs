//! The probe's Linux step (`probe::self_confine`): apply Landlock and seccomp to itself, then
//! check from inside that they really applied. The probe's own checks (canary, write,
//! sentinel port) run after this, under the same limits, and the command inherits them.
//!
//! The check reads back what the kernel says, not what was asked for:
//!
//! - `/proc/self/status`: `NoNewPrivs: 1`, `Seccomp: 2` and at least the filters installed;
//! - `ptrace(PTRACE_TRACEME)` fails with `EPERM` (seccomp is live, not only listed);
//! - full level: every namespace (user, mount, pid, network, IPC) differs from the host's,
//!   which the backend read before the spawn;
//! - reduced level: the Landlock ruleset is fully enforced at ABI 3 or newer.
//!
//! Any failure means the probe reports `check.self_confine` and never starts the command.

use std::ffi::OsString;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::enforce::{self, LandlockState, Rules};
use super::Level;

/// What the backend tells the probe (one `--backend-arg`, JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfineConfig {
    /// The level the backend set up.
    pub level: Level,
    /// Landlock: read, list and execute.
    pub read: Vec<PathBuf>,
    /// Landlock: everything.
    pub write: Vec<PathBuf>,
    /// Landlock: device files (read, write, truncate).
    pub dev: Vec<PathBuf>,
    /// The host's namespaces, read by the backend (full level: the probe's must all differ).
    pub host_ns: Namespaces,
    /// How many seccomp filters the probe must see.
    pub min_filters: u32,
    /// True only for `Purpose::DependencyInstall` with `outbound_internet: true` at `Level::Full`:
    /// bwrap keeps the host network namespace so installs can reach registries while `user`,
    /// `mnt`, `pid`, and `ipc` namespaces must still all differ from `host_ns`.
    #[serde(default)]
    pub share_host_net: bool,
}

/// The namespace ids of a process (targets of `/proc/self/ns/*`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Namespaces {
    pub user: String,
    pub mnt: String,
    pub pid: String,
    pub net: String,
    pub ipc: String,
}

impl Namespaces {
    /// This process's namespaces.
    pub fn current() -> Self {
        let link = |name: &str| {
            std::fs::read_link(format!("/proc/self/ns/{name}"))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        Self {
            user: link("user"),
            mnt: link("mnt"),
            pid: link("pid"),
            net: link("net"),
            ipc: link("ipc"),
        }
    }

    /// `true` when every namespace is known on both sides and differs from `host`.
    pub fn all_differ_from(&self, host: &Namespaces) -> bool {
        [
            (&self.user, &host.user),
            (&self.mnt, &host.mnt),
            (&self.pid, &host.pid),
            (&self.net, &host.net),
            (&self.ipc, &host.ipc),
        ]
        .iter()
        .all(|(mine, host)| !mine.is_empty() && !host.is_empty() && mine != host)
    }

    /// `true` when `user`, `mnt`, `pid`, and `ipc` namespaces are known on both sides and differ
    /// from `host` (used when `share_host_net` intentionally keeps the host network namespace for
    /// `Purpose::DependencyInstall` outbound internet).
    pub fn all_differ_except_net(&self, host: &Namespaces) -> bool {
        [
            (&self.user, &host.user),
            (&self.mnt, &host.mnt),
            (&self.pid, &host.pid),
            (&self.ipc, &host.ipc),
        ]
        .iter()
        .all(|(mine, host)| !mine.is_empty() && !host.is_empty() && mine != host)
    }
}

/// Why self-confinement failed. Closed codes; the probe reports them all as
/// `check.self_confine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfineError {
    /// Not exactly one backend argument, or not a valid config.
    BadConfig,
    /// Applying Landlock or seccomp failed.
    Enforce(enforce::EnforceError),
    /// `NoNewPrivs` is not set.
    NoNewPrivs,
    /// Seccomp is not in filter mode, or filters are missing, or ptrace still works.
    Seccomp,
    /// Landlock is not fully enforced at the needed ABI (reduced level).
    Landlock,
    /// Not in fresh namespaces (full level).
    Namespaces,
    /// Inherited file descriptors could not be made close-on-exec.
    Fds,
}

/// `NoNewPrivs`, `Seccomp` and `Seccomp_filters` from the text of `/proc/self/status`.
pub fn parse_proc_status(text: &str) -> (bool, u8, u32) {
    let (mut nnp, mut mode, mut filters) = (false, 0u8, 0u32);
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key {
            "NoNewPrivs" => nnp = value == "1",
            "Seccomp" => mode = value.parse().unwrap_or(0),
            "Seccomp_filters" => filters = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    (nnp, mode, filters)
}

/// What the probe saw after enforcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    pub no_new_privs: bool,
    pub seccomp_mode: u8,
    pub seccomp_filters: u32,
    pub ptrace_denied: bool,
    pub landlock: LandlockState,
    pub landlock_abi: u8,
    pub namespaces: Namespaces,
}

/// The verdict on what the probe saw. Pure, so it is unit-tested on every OS build.
pub fn judge(config: &ConfineConfig, seen: &Observed) -> Result<(), ConfineError> {
    if !seen.no_new_privs {
        return Err(ConfineError::NoNewPrivs);
    }
    if seen.seccomp_mode != 2 || seen.seccomp_filters < config.min_filters || !seen.ptrace_denied {
        return Err(ConfineError::Seccomp);
    }
    match config.level {
        Level::Reduced => {
            if seen.landlock != LandlockState::Full || seen.landlock_abi < 3 {
                return Err(ConfineError::Landlock);
            }
        }
        Level::Full => {
            let ok = if config.share_host_net {
                seen.namespaces.all_differ_except_net(&config.host_ns)
            } else {
                seen.namespaces.all_differ_from(&config.host_ns)
            };
            if !ok {
                return Err(ConfineError::Namespaces);
            }
        }
    }
    Ok(())
}

/// Marks every inherited descriptor above stderr close-on-exec, so the command can't use a
/// descriptor the host leaked (an open folder outside the mounts, say) to get around the
/// mounts or Landlock. Runs before Landlock, while `/proc/self/fd` is still readable.
fn cloexec_inherited_fds() -> Result<(), ConfineError> {
    use nix::fcntl::{fcntl, FcntlArg, FdFlag};
    let fds: Vec<i32> = std::fs::read_dir("/proc/self/fd")
        .map_err(|_| ConfineError::Fds)?
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .filter(|fd| *fd > 2)
        .collect();
    for fd in fds {
        match fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)) {
            // The listing's own descriptor is closed by now.
            Ok(_) | Err(nix::errno::Errno::EBADF) => {}
            Err(_) => return Err(ConfineError::Fds),
        }
    }
    Ok(())
}

/// Applies Landlock and seccomp from the probe's backend arguments, then checks them.
pub fn self_confine(backend_args: &[OsString]) -> Result<(), ConfineError> {
    let [arg] = backend_args else {
        return Err(ConfineError::BadConfig);
    };
    let config: ConfineConfig = arg
        .to_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .ok_or(ConfineError::BadConfig)?;
    cloexec_inherited_fds()?;
    let rules = Rules {
        read: config.read.clone(),
        write: config.write.clone(),
        dev: config.dev.clone(),
    };
    let landlock = enforce::apply_landlock(config.level, &rules).map_err(ConfineError::Enforce)?;
    enforce::apply_seccomp(config.level).map_err(ConfineError::Enforce)?;

    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let (no_new_privs, seccomp_mode, seccomp_filters) = parse_proc_status(&status);
    let ptrace_denied = matches!(nix::sys::ptrace::traceme(), Err(nix::errno::Errno::EPERM));
    let seen = Observed {
        no_new_privs,
        seccomp_mode,
        seccomp_filters,
        ptrace_denied,
        landlock: landlock.state,
        landlock_abi: landlock.abi,
        namespaces: Namespaces::current(),
    };
    judge(&config, &seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ns(tag: &str) -> Namespaces {
        Namespaces {
            user: format!("user:[{tag}1]"),
            mnt: format!("mnt:[{tag}2]"),
            pid: format!("pid:[{tag}3]"),
            net: format!("net:[{tag}4]"),
            ipc: format!("ipc:[{tag}5]"),
        }
    }

    fn config(level: Level) -> ConfineConfig {
        ConfineConfig {
            level,
            read: vec![],
            write: vec![],
            dev: vec![],
            host_ns: ns("1"),
            min_filters: 3,
            share_host_net: false,
        }
    }

    fn seen() -> Observed {
        Observed {
            no_new_privs: true,
            seccomp_mode: 2,
            seccomp_filters: 3,
            ptrace_denied: true,
            landlock: LandlockState::Full,
            landlock_abi: 4,
            namespaces: ns("9"),
        }
    }

    #[test]
    fn status_parser_reads_the_three_fields() {
        let text = "Name:\tsh\nNoNewPrivs:\t1\nSeccomp:\t2\nSeccomp_filters:\t3\n";
        assert_eq!(parse_proc_status(text), (true, 2, 3));
        assert_eq!(parse_proc_status("Seccomp:\t0\n"), (false, 0, 0));
    }

    #[test]
    fn judge_fails_closed_on_each_missing_layer() {
        let full = config(Level::Full);
        let reduced = config(Level::Reduced);
        assert_eq!(judge(&full, &seen()), Ok(()));
        assert_eq!(judge(&reduced, &seen()), Ok(()));

        let mut s = seen();
        s.no_new_privs = false;
        assert_eq!(judge(&full, &s), Err(ConfineError::NoNewPrivs));
        for s in [
            Observed {
                seccomp_mode: 0,
                ..seen()
            },
            Observed {
                seccomp_filters: 2,
                ..seen()
            },
            Observed {
                ptrace_denied: false,
                ..seen()
            },
        ] {
            assert_eq!(judge(&full, &s), Err(ConfineError::Seccomp));
        }
        for s in [
            Observed {
                landlock: LandlockState::Partial,
                ..seen()
            },
            Observed {
                landlock_abi: 2,
                ..seen()
            },
        ] {
            assert_eq!(judge(&reduced, &s), Err(ConfineError::Landlock));
            // The full level has the mount namespace as its wall; Landlock is extra there.
            assert_eq!(judge(&full, &s), Ok(()));
        }
        let mut s = seen();
        s.namespaces.net = full.host_ns.net.clone();
        assert_eq!(judge(&full, &s), Err(ConfineError::Namespaces));
        let mut s = seen();
        s.namespaces.pid.clear();
        assert_eq!(judge(&full, &s), Err(ConfineError::Namespaces));
    }

    #[test]
    fn bad_backend_args_fail_closed() {
        assert_eq!(self_confine(&[]), Err(ConfineError::BadConfig));
        assert_eq!(
            self_confine(&["landlock".into()]),
            Err(ConfineError::BadConfig)
        );
        let json = serde_json::to_string(&config(Level::Full)).expect("json");
        assert_eq!(
            self_confine(&[json.clone().into(), json.into()]),
            Err(ConfineError::BadConfig)
        );
    }
}
