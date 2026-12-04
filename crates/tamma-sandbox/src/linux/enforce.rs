//! Landlock and seccomp, applied by the probe to itself before its checks and before it
//! becomes the command. Both survive `execve` and are inherited by every child.

use std::collections::BTreeMap;
use std::os::fd::{AsFd, AsRawFd};
use std::path::{Path, PathBuf};

use landlock::{
    Access, AccessFs, AccessNet, BitFlags, CompatLevel, Compatible, LandlockStatus, PathBeneath,
    PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus, Scope, ABI,
};
use seccompiler::{
    sock_filter, BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition,
    SeccompFilter, SeccompRule, TargetArch,
};

use super::Level;

/// Why enforcement failed. Closed codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnforceError {
    /// This CPU has no seccomp filter here.
    Arch,
    /// Landlock is missing or too old for the level.
    Landlock,
    /// The kernel refused a seccomp filter.
    Seccomp,
}

/// Landlock's enforcement as the probe saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandlockState {
    /// Every requested right is enforced.
    Full,
    /// Some rights are enforced.
    Partial,
    /// Not enforced.
    None,
}

/// The Landlock ABI whose file-system rights the backend handles. ABI 3 adds truncate, so
/// a read-only file can't be emptied.
const FS_ABI: ABI = ABI::V3;

/// What Landlock did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LandlockOutcome {
    /// Enforcement of the requested file-system rights.
    pub state: LandlockState,
    /// The kernel's ABI (0 when none).
    pub abi: u8,
}

/// The folders and files Landlock allows.
#[derive(Debug, Clone, Default)]
pub struct Rules {
    /// Read, list and execute.
    pub read: Vec<PathBuf>,
    /// Everything.
    pub write: Vec<PathBuf>,
    /// Device files: read, write and truncate (for `> /dev/null`).
    pub dev: Vec<PathBuf>,
}

fn abi_number(status: &LandlockStatus) -> u8 {
    match status {
        LandlockStatus::Available { effective_abi, .. } => *effective_abi as u8,
        _ => 0,
    }
}

/// Applies Landlock in two layers.
///
/// 1. The file-system allow-list (ABI 3 rights). At [`Level::Reduced`] this is a hard
///    requirement and must come back fully enforced; at [`Level::Full`] it is best effort
///    (the mount namespace is the main wall). It handles nothing newer than ABI 3, so on any
///    ABI-3 kernel its status is "fully enforced".
/// 2. Extras the kernel has, in their own layer so they never turn layer 1 into "partly
///    enforced": TCP bind/connect with no port allowed (ABI 4, reduced level only) and
///    signal and abstract-socket scoping (ABI 6).
pub fn apply_landlock(level: Level, rules: &Rules) -> Result<LandlockOutcome, EnforceError> {
    let hard = level == Level::Reduced;
    let compat = if hard {
        CompatLevel::HardRequirement
    } else {
        CompatLevel::BestEffort
    };
    let fs_all = AccessFs::from_all(FS_ABI);
    let read = AccessFs::from_read(FS_ABI);
    let file_only = AccessFs::from_file(FS_ABI);
    let dev = AccessFs::ReadFile | AccessFs::WriteFile | AccessFs::Truncate;

    let build = || -> Result<_, landlock::RulesetError> {
        let mut created = Ruleset::default()
            .set_compatibility(compat)
            .handle_access(fs_all)?
            .create()?;
        let mut add =
            |path: &Path, access: BitFlags<AccessFs>| -> Result<(), landlock::RulesetError> {
                let Ok(fd) = PathFd::new(path) else {
                    // A folder that vanished since the host checked it: nothing to allow.
                    return Ok(());
                };
                // Decide on what was opened, not on a second lookup of the path.
                let is_dir = nix::sys::stat::fstat(fd.as_fd().as_raw_fd())
                    .is_ok_and(|st| st.st_mode & libc::S_IFMT == libc::S_IFDIR);
                let access = if is_dir { access } else { access & file_only };
                (&mut created).add_rule(PathBeneath::new(fd, access))?;
                Ok(())
            };
        for p in &rules.read {
            add(p, read)?;
        }
        for p in &rules.write {
            add(p, fs_all)?;
        }
        for p in &rules.dev {
            add(p, dev)?;
        }
        created.restrict_self()
    };
    let status = build().map_err(|_| EnforceError::Landlock)?;
    let state = match status.ruleset {
        RulesetStatus::FullyEnforced => LandlockState::Full,
        RulesetStatus::PartiallyEnforced => LandlockState::Partial,
        RulesetStatus::NotEnforced => LandlockState::None,
    };
    let abi = abi_number(&status.landlock);
    if hard && (state != LandlockState::Full || abi < 3) {
        return Err(EnforceError::Landlock);
    }
    apply_extras(hard, abi)?;
    Ok(LandlockOutcome { state, abi })
}

/// Layer 2: only what this kernel's ABI has, so each part is enforced as asked.
fn apply_extras(reduced: bool, abi: u8) -> Result<(), EnforceError> {
    let net = reduced && abi >= 4;
    let scope = abi >= 6;
    if !net && !scope {
        return Ok(());
    }
    let build = || -> Result<_, landlock::RulesetError> {
        let mut ruleset = Ruleset::default().set_compatibility(CompatLevel::HardRequirement);
        if net {
            ruleset = ruleset.handle_access(AccessNet::from_all(ABI::V4))?;
        }
        if scope {
            ruleset = ruleset.scope(Scope::from_all(ABI::V6))?;
        }
        ruleset.create()?.restrict_self()
    };
    match build() {
        Ok(status) if status.ruleset == RulesetStatus::FullyEnforced => Ok(()),
        _ => Err(EnforceError::Landlock),
    }
}

fn target_arch() -> Result<TargetArch, EnforceError> {
    match std::env::consts::ARCH {
        "x86_64" => Ok(TargetArch::x86_64),
        "aarch64" => Ok(TargetArch::aarch64),
        _ => Err(EnforceError::Arch),
    }
}

/// How many seccomp filters [`apply_seccomp`] installs on this CPU.
pub fn filter_count() -> u32 {
    if cfg!(target_arch = "x86_64") {
        3
    } else {
        2
    }
}

/// Syscalls that always fail with `EPERM`: debugging other processes, mounts and
/// namespaces, kernel keyrings, eBPF, perf, io_uring (its operations bypass seccomp),
/// module and kexec loading, and a few more that only matter for escapes.
fn denied_syscalls() -> Vec<i64> {
    let v = vec![
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_pidfd_getfd,
        libc::SYS_process_madvise,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_chroot,
        libc::SYS_move_mount,
        libc::SYS_open_tree,
        libc::SYS_fsopen,
        libc::SYS_fsconfig,
        libc::SYS_fsmount,
        libc::SYS_fspick,
        libc::SYS_mount_setattr,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_kexec_load,
        libc::SYS_kexec_file_load,
        libc::SYS_init_module,
        libc::SYS_finit_module,
        libc::SYS_delete_module,
        libc::SYS_reboot,
        libc::SYS_swapon,
        libc::SYS_swapoff,
        libc::SYS_acct,
        libc::SYS_syslog,
        libc::SYS_quotactl,
        libc::SYS_open_by_handle_at,
        libc::SYS_name_to_handle_at,
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
        libc::SYS_io_uring_register,
        libc::SYS_fanotify_init,
        libc::SYS_vhangup,
    ];
    #[cfg(target_arch = "x86_64")]
    let v = {
        let mut v = v;
        v.extend([libc::SYS_iopl, libc::SYS_ioperm, libc::SYS_uselib]);
        v
    };
    v
}

fn cond(
    arg: u8,
    len: SeccompCmpArgLen,
    op: SeccompCmpOp,
    value: u64,
) -> Result<SeccompCondition, EnforceError> {
    SeccompCondition::new(arg, len, op, value).map_err(|_| EnforceError::Seccomp)
}

fn rule(conds: Vec<SeccompCondition>) -> Result<SeccompRule, EnforceError> {
    SeccompRule::new(conds).map_err(|_| EnforceError::Seccomp)
}

/// `TIOCSTI` and `TIOCLINUX` (the same on every Linux CPU; libc types them per target).
const TIOCSTI: u64 = 0x5412;
/// The socket-type bits of `socketpair`'s type argument (the rest are `SOCK_CLOEXEC` and
/// `SOCK_NONBLOCK`).
const SOCK_TYPE_MASK: u64 = 0xf;
const TIOCLINUX: u64 = 0x541C;

/// The main deny filter for `level`.
pub fn deny_filter(level: Level) -> Result<BpfProgram, EnforceError> {
    let arch = target_arch()?;
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    for nr in denied_syscalls() {
        rules.insert(nr, Vec::new());
    }

    // clone() that creates any namespace.
    let ns_flags = [
        libc::CLONE_NEWUSER,
        libc::CLONE_NEWNS,
        libc::CLONE_NEWNET,
        libc::CLONE_NEWPID,
        libc::CLONE_NEWIPC,
        libc::CLONE_NEWUTS,
        libc::CLONE_NEWCGROUP,
    ];
    let mut clone_rules = Vec::new();
    for flag in ns_flags {
        let flag = flag as u64;
        clone_rules.push(rule(vec![cond(
            0,
            SeccompCmpArgLen::Qword,
            SeccompCmpOp::MaskedEq(flag),
            flag,
        )?])?);
    }
    rules.insert(libc::SYS_clone, clone_rules);

    // Typing into the controlling terminal (TIOCSTI) and console tricks (TIOCLINUX). The
    // kernel reads the request as 32 bits, so compare 32 bits.
    rules.insert(
        libc::SYS_ioctl,
        vec![
            rule(vec![cond(
                1,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::Eq,
                TIOCSTI,
            )?])?,
            rule(vec![cond(
                1,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::Eq,
                TIOCLINUX,
            )?])?,
        ],
    );

    // `socketpair` is for Unix pairs only (no other family makes pairs anyway).
    let mut socketpair_rules = vec![rule(vec![cond(
        0,
        SeccompCmpArgLen::Dword,
        SeccompCmpOp::Ne,
        libc::AF_UNIX as u64,
    )?])?];
    if level == Level::Reduced {
        // Stream and seqpacket pairs only: a datagram pair could still `sendto` a Unix
        // socket path (journald, syslog) on kernels before 6.12, and Unix `SOCK_RAW`
        // quietly becomes `SOCK_DGRAM`. So every other type value is refused (an allow-list:
        // seccomp can only compare masked values for equality).
        for t in 0..=SOCK_TYPE_MASK {
            if t != libc::SOCK_STREAM as u64 && t != libc::SOCK_SEQPACKET as u64 {
                socketpair_rules.push(rule(vec![cond(
                    1,
                    SeccompCmpArgLen::Dword,
                    SeccompCmpOp::MaskedEq(SOCK_TYPE_MASK),
                    t,
                )?])?);
            }
        }
    }
    rules.insert(libc::SYS_socketpair, socketpair_rules);

    match level {
        // No network namespace: no sockets at all (a Unix socket path like a Docker or
        // D-Bus socket would be a way out), and no `connect` or `bind` on anything.
        // No IPC namespace either: no System V IPC and no POSIX message queues, so the
        // user's other shared memory, queues and semaphores are out of reach.
        Level::Reduced => {
            for nr in [
                libc::SYS_socket,
                libc::SYS_connect,
                libc::SYS_bind,
                libc::SYS_mq_open,
                libc::SYS_mq_unlink,
                libc::SYS_mq_timedsend,
                libc::SYS_mq_timedreceive,
                libc::SYS_mq_notify,
                libc::SYS_mq_getsetattr,
                libc::SYS_shmget,
                libc::SYS_shmat,
                libc::SYS_shmctl,
                libc::SYS_msgget,
                libc::SYS_msgsnd,
                libc::SYS_msgrcv,
                libc::SYS_msgctl,
                libc::SYS_semget,
                libc::SYS_semop,
                libc::SYS_semctl,
                libc::SYS_semtimedop,
            ] {
                rules.insert(nr, Vec::new());
            }
        }
        // Inside the private network namespace: Unix, IPv4, IPv6 and netlink only (no
        // vsock, packet or other families that reach outside the namespace).
        Level::Full => {
            let allowed = [
                libc::AF_UNIX,
                libc::AF_INET,
                libc::AF_INET6,
                libc::AF_NETLINK,
            ];
            let conds = allowed
                .iter()
                .map(|af| cond(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, *af as u64))
                .collect::<Result<Vec<_>, _>>()?;
            rules.insert(libc::SYS_socket, vec![rule(conds)?]);
        }
    }

    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM as u32),
        arch,
    )
    .map_err(|_| EnforceError::Seccomp)?;
    BpfProgram::try_from(filter).map_err(|_| EnforceError::Seccomp)
}

/// `clone3` fails with `ENOSYS`, so libc falls back to `clone`, whose flags the deny filter
/// can see (`clone3` passes them in memory, out of seccomp's reach).
pub fn clone3_filter() -> Result<BpfProgram, EnforceError> {
    let arch = target_arch()?;
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    rules.insert(libc::SYS_clone3, Vec::new());
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::ENOSYS as u32),
        arch,
    )
    .map_err(|_| EnforceError::Seccomp)?;
    BpfProgram::try_from(filter).map_err(|_| EnforceError::Seccomp)
}

/// x86-64 only: refuse the x32 syscall table (numbers with bit 30 set). The deny filter
/// matches exact numbers, so x32 aliases of the denied calls would slip past it.
pub fn x32_filter() -> BpfProgram {
    const LD_W_ABS: u16 = 0x20;
    const JEQ_K: u16 = 0x15;
    const JGE_K: u16 = 0x35;
    const RET_K: u16 = 0x06;
    const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
    const X32_BIT: u32 = 0x4000_0000;
    const RET_KILL_PROCESS: u32 = 0x8000_0000;
    const RET_ERRNO: u32 = 0x0005_0000;
    const RET_ALLOW: u32 = 0x7fff_0000;
    let ins = |code, jt, jf, k| sock_filter { code, jt, jf, k };
    vec![
        ins(LD_W_ABS, 0, 0, 4),
        ins(JEQ_K, 1, 0, AUDIT_ARCH_X86_64),
        ins(RET_K, 0, 0, RET_KILL_PROCESS),
        ins(LD_W_ABS, 0, 0, 0),
        ins(JGE_K, 0, 1, X32_BIT),
        ins(RET_K, 0, 0, RET_ERRNO | libc::EPERM as u32),
        ins(RET_K, 0, 0, RET_ALLOW),
    ]
}

/// Installs every seccomp filter for `level` (this also sets `NoNewPrivs`).
pub fn apply_seccomp(level: Level) -> Result<(), EnforceError> {
    let mut programs = vec![deny_filter(level)?, clone3_filter()?];
    if cfg!(target_arch = "x86_64") {
        programs.push(x32_filter());
    }
    for p in &programs {
        seccompiler::apply_filter(p).map_err(|_| EnforceError::Seccomp)?;
    }
    Ok(())
}

/// `true` when the kernel has Landlock with at least the ABI the reduced level needs.
/// Creates (and drops) a ruleset; restricts nothing.
pub fn landlock_supported() -> bool {
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(FS_ABI))
        .and_then(|r| r.create())
        .is_ok()
}
