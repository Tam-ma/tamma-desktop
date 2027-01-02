# Linux sandbox for commands

**Issue:** #316 (Linear TAM-86). **Crate:** `crates/tamma-sandbox`, module `linux`.
**Builds on:** the policy model, `Backend` trait, probe and self-test from #363.

The Linux backend confines the probe the same way Seatbelt does on macOS. The probe checks the
limits from inside and only then becomes the command. A spawn counts as confined only when the
self-test passed at start-up **and** this spawn's probe reported `ok` (`Confined` receipt).
Anything else fails closed: no `Sandbox`, or a spawn error, and `sandbox_verified` stays false.

## Two levels

`Sandbox::start` tries them in this order and keeps the first whose self-test passes.

### Full: `linux_bwrap` (bwrap + Landlock + seccomp)

- **bwrap.** Only `/usr/bin/bwrap` is used. It must be root-owned and not writable by group or
  others, in root-owned folders. It is never looked up on `PATH`.
- **Namespaces.** `--unshare-all` creates new user, mount, pid, network, IPC, UTS and cgroup
  namespaces. `--cap-drop ALL` drops every capability. `--new-session` starts a new session,
  so the command has no controlling terminal.
- **What is mounted.** Only these, then `/` is remounted read-only:
  - the policy's read roots, read-only;
  - a fresh `/proc` and `/dev`;
  - the probe;
  - the run and scratch folders and the policy's `write_files`, writable.

  Home, the state root, other projects and other apps' folders are simply not there.
- **Deny rules.**
  - A deny rule that falls inside a read root is covered with `/dev/null` or an empty read-only
    folder. Examples: `~/.cargo/credentials.toml`, and any `.env*` name below a read root.
  - A read root inside a denied path is not mounted.
  - The run's `.git` is mounted read-only, whether it is a folder or a git worktree's `.git`
    file. When it is missing, an empty read-only folder takes its place. bwrap creates that
    empty folder in the run folder.
- **Links.** bwrap follows a link at a mount's destination and mounts over its target.
  - A `.git` (or any write-denied path) that is a link is refused
    (`sandbox.policy_not_expressible`). So are a link as the run folder, scratch folder,
    probe or a write file.
  - A link that matches a deny rule inside a read root (a `.env*` link in a toolchain, say)
    is not covered. Its target is judged where it really is: a target under a deny rule is
    covered there, and a target outside the read roots is not mounted at all. This matches
    Seatbelt, which resolves paths before it checks them.
  - **The trade-off.** Covering a link would cover its target: `.env -> /usr/bin/sh` in a
    toolchain would hide the shell from every command. So a `.env*` link whose target has
    an ordinary name, inside a mounted read root, stays readable through the link. Only
    the link's name matches the rule, not the file. macOS behaves the same way.
- **Probe step.** Before its checks, the probe applies Landlock (best effort; the mounts are
  the main wall) and seccomp.
- **Terminals.** `/dev` is bwrap's own, with a fresh `devpts`, so the command can't reach the
  person's terminals.

### Reduced: `linux_landlock` (Landlock + seccomp)

This level is for machines without bwrap or without unprivileged user namespaces.

- **Landlock.** The probe applies it as an allow-list, in two layers:
  1. The file rules, which must be fully enforced at ABI 3 or newer. ABI 3 handles truncate,
     so read-only files can't be emptied.
  2. A second ruleset with what newer kernels add: TCP bind and connect denied (ABI 4) and
     signals and abstract Unix sockets scoped to the sandbox (ABI 6). It is only applied when
     the kernel has it, and then it must be fully enforced.

  Two layers, because one ruleset that asks for ABI 4 or 6 rights on an ABI 3 kernel would
  come back "partially enforced" and fail the check.
- **Seccomp, extra rules at this level.**
  - `socket()`, `connect()` and `bind()` are blocked. Without a network namespace, a Unix
    socket such as Docker's or D-Bus's would be a way out.
  - `socketpair()` works only for Unix stream and seqpacket pairs. Every other type is
    refused, including `SOCK_RAW`, which a Unix socket quietly turns into a datagram
    socket.
  - System V IPC and POSIX message queues (`mq_*`) are blocked.
- **Terminals.** `/dev` is the host's, so only `null`, `zero`, `full`, `random` and
  `urandom` are open to the command. `/dev/tty`, `/dev/ptmx` and `/dev/pts` are not.
- **`/proc`.** Without a pid namespace, `/proc` is limited to the command's own process folder
  and machine-wide files, so other processes' command lines can't be read.
- **What it refuses.** Landlock can't take a path back below a folder it allows. So this level
  refuses (`sandbox.policy_not_expressible`) a policy that needs that:
  - the run's read-only `.git`, which every #363 policy has;
  - a deny rule inside a read root.

  So today, **without bwrap, nothing is confined.** See the open question below.

### Seccomp (both levels)

These calls fail with `EPERM`:

- **Other processes:** `ptrace`, `process_vm_readv` and `process_vm_writev`, `pidfd_getfd`,
  `process_madvise`.
- **Mounts:** `mount`, `umount2`, `pivot_root`, `chroot`, `move_mount`, `open_tree`, `fsopen`,
  `fsconfig`, `fsmount`, `fspick`, `mount_setattr`.
- **Namespaces:** `unshare`, `setns`, and `clone` with any namespace flag.
- **Keyrings:** `keyctl`, `add_key`, `request_key`.
- **Kernel features:**
  - `bpf`, `perf_event_open`, `userfaultfd`;
  - `io_uring_*`, whose operations bypass seccomp;
  - module and kexec loading.
- **System:**
  - `reboot`, `swapon` and `swapoff`, `acct`, `syslog`, `quotactl`;
  - `open_by_handle_at`, `name_to_handle_at`, `fanotify_init`, `vhangup`;
  - on x86-64: `iopl`, `ioperm` and `uselib`.
- **Terminal:** the `TIOCSTI` and `TIOCLINUX` ioctls.
- **Sockets at the full level:** any family other than Unix, IPv4, IPv6 and netlink. These
  four only reach the sandbox's own network namespace.
- **Socket pairs:** any family other than Unix.

There are three more filters and rules:

- `clone3` fails with `ENOSYS`, so libc falls back to `clone`, whose flags seccomp can see.
- On x86-64, x32 syscall numbers are refused, since they would slip past the deny list.
- A foreign syscall architecture is killed.

Only x86-64 and arm64 are supported.

## Network

The policy allows loopback only to the run's ports and the proxy. Neither level can let only
those through yet: that needs the proxy (#363, PR 4) forwarded into the namespace. Until then,
a policy with ports or a proxy is refused (`sandbox.policy_not_expressible`), and confined
commands have no network at all.

## The per-spawn check on Linux

The backend passes one `--backend-arg` to the probe, holding:

- the Landlock paths;
- the host's namespace ids;
- the number of seccomp filters.

Inside the sandbox, `probe::self_confine` → `linux::confine::self_confine` applies Landlock
and seccomp. Then it reads back what the kernel says:

- `/proc/self/status` shows `NoNewPrivs: 1`, `Seccomp: 2`, and at least the expected
  `Seccomp_filters`;
- `ptrace(PTRACE_TRACEME)` fails with `EPERM`, so seccomp is live, not only listed;
- **full level:** the user, mount, pid, network and IPC namespaces all differ from the host's;
- **reduced level:** the Landlock ruleset is fully enforced at ABI 3 or newer.

`Seccomp_filters` appeared in Linux 5.9. On older kernels it is missing, so the check fails
closed. The expected count is the filters the verifier already has (inherited from its own
parent, a container for example) plus the ones the probe adds.

If any of these fails, the probe reports `check.self_confine`, exits 121 and never starts the
command.

Two more steps protect the command from what the host hands it:

- **Inherited descriptors.** Before Landlock, the probe marks every descriptor above stderr
  close-on-exec. A descriptor the host leaked, such as an open folder outside the mounts,
  can't reach the command.
- **Loader variables.** `LD_*` and the variables glibc ignores for set-uid programs
  (`GCONV_PATH`, `GLIBC_TUNABLES`, `LOCPATH`, `TZDIR` and the like) would load code into
  bwrap or the probe before anything is confined. #363's verifier refuses a spawn that sets
  any of them (`sandbox.env_rejected`), before anything starts. The policy's own variables
  are set last, so the caller can't override them.

## What Linux can't do here

- **Old kernels.**
  - Landlock needs 5.13. The reduced level needs ABI 3 (6.2).
  - TCP rules need ABI 4 (6.7). Signal scoping needs ABI 6 (6.12).
  - The per-spawn check reads `Seccomp_filters`, which needs 5.9. Older kernels fail closed.
- **Landlock not enabled.** Some distros build it but leave it out of the boot `lsm=` list.
- **Unprivileged user namespaces off.** bwrap then fails, and the reduced level applies:
  - Ubuntu 23.10 and later: `kernel.apparmor_restrict_unprivileged_userns=1`, unless an
    AppArmor profile allows bwrap;
  - Debian's older `kernel.unprivileged_userns_clone=0`;
  - `user.max_user_namespaces=0` (some RHEL setups);
  - hardened kernels;
  - Docker's default seccomp profile.
- **Reduced-level gaps** (if the owner allows that level):
  - on kernels before 6.12, the command can still signal the user's other processes;
  - child processes can't read their own `/proc/self`;
  - a hardlink into the run folder that existed before the run still points at its file.
- **Name rules cost a scan.**
  - `.env*` anywhere outside the run is enforced by scanning the read roots for matching
    names and covering each one.
  - Root-owned roots are scanned once per process. User-owned roots, such as toolchains
    under home, are scanned on every spawn.
  - A root over 5 million entries makes the policy refused.
  - A `.env*` file that appears in a root-owned read root after start-up is not covered until
    restart.
- **No `--die-with-parent`.** bwrap ties it to the spawning thread, which in an async runtime
  can exit while the command still runs. The run's own process management stops commands.
- **The empty `.git` folder.** At the full level, a run folder without `.git` gets an empty
  `.git` folder, which is the mount point that keeps one from being made.
- **`TAMMA_SANDBOX_WRITE_ROOTS` at the reduced level.** At the full (bwrap) level, write roots
  keep the run folder read-only (unless a root holds it) and limit writable binds and Landlock
  write rules to the roots and the scratch folder, with `.git` still mounted read-only. The
  reduced (Landlock-only) level continues to refuse write-roots policies
  (`sandbox.policy_not_expressible`) rather than dropping them.
  - Shared socket folders (`/tmp`, `/run`, `/dev/shm`, `/var/run`, `$XDG_RUNTIME_DIR`) are
    refused as write roots themselves, while subfolders below them stay allowed — do not pick a
    subfolder below `/tmp` or `/run` that holds host Unix sockets (such as `tmux-*`, `ssh-*`,
    or `gnupg`), because seccomp allows `AF_UNIX`.
  - When a write root strictly contains `run_root`, `scratch`, or a denied `.git` parent, each
    intermediate folder is pinned as its own bind mount so it cannot be renamed or swapped;
    `rename(2)` between a pinned folder and its parent or a sibling therefore returns `EXDEV`
    (so `mv` falls back to copying on Linux).

## Open question for the owner

**Without bwrap, should Linux confine at all?** The reduced level can enforce everything
except "the run's `.git` stays read-only" and "deny rules inside a read root". Options:

- **(a)** Without bwrap, stay unverified. This is the current, safest choice.
- **(b)** Allow the reduced level for policies whose only gap is `.git`, and have Tamma check
  `.git` after each command instead.

## Tests

`crates/tamma-sandbox/tests/linux.rs` (Linux only). The full level runs through `Sandbox`.
The reduced level's mechanism runs through the probe directly, with the config the backend
builds. The tests cover:

- **Writes outside the run:** through `..`, symlinks (left by the host and made by the
  command), `/proc/self/root` and `/proc/self/cwd`, and hardlinks to outside files and to the
  canary.
- **Reads:** the canary, the state root, every other app's folder and other projects.
  Credentials and `.env*` files inside a toolchain root are hidden; the toolchain itself and
  the run's own `.env` stay readable.
- **The run's `.git`** stays read-only, as a folder or as a git worktree's `.git` file. A
  `.git` link is refused, and nothing is made at its target.
- **Links in a read root:** `.env*` links to a credential, to a secret outside the mounts,
  and dangling ones neither leak nor break the spawn.
- **What the host hands over:** an inherited descriptor is closed; loader variables are
  refused before bwrap starts; the caller can't override the policy's environment.
- **Reduced level:** no `/dev/tty` or `/dev/ptmx`, and no datagram socket pairs.
- **Network:** bash `/dev/tcp`, Python, and DNS.
- **ptrace:** attaching to a host process, and `PTRACE_TRACEME`.
- **Other processes:** their command lines can't be read.
- **Namespaces and mounts:** creating either fails.
- **A bad confinement config:** the command does not run.
- **Refusals:** the reduced level refuses the default policy, and policies with ports or a
  proxy are refused.

CI runs the tests twice:

1. as the runner comes, with `TAMMA_SANDBOX_REQUIRE=reduced`;
2. with bubblewrap installed and user namespaces allowed, with
   `TAMMA_SANDBOX_REQUIRE=full,reduced`.

A missing level fails the job instead of being skipped.
