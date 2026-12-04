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
  namespaces. `--cap-drop ALL` drops every capability.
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
  - The run's `.git` is mounted read-only. When it is missing, an empty read-only folder takes
    its place. bwrap creates that empty folder in the run folder.
- **Probe step.** Before its checks, the probe applies Landlock (best effort; the mounts are
  the main wall) and seccomp.

### Reduced: `linux_landlock` (Landlock + seccomp)

This level is for machines without bwrap or without unprivileged user namespaces.

- **Landlock.** The probe applies it as an allow-list. ABI 3 or newer is required; ABI 3
  handles truncate, so read-only files can't be emptied.
- **Seccomp, extra rules at this level.**
  - Every `socket()` call is blocked. Without a network namespace, a Unix socket such as
    Docker's or D-Bus's would be a way out.
  - System V IPC is blocked.
  - With Landlock ABI 4 or newer, TCP bind and connect are denied too.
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

If any of these fails, the probe reports `check.self_confine`, exits 121 and never starts the
command. After that come #363's own checks, under the same limits. The probe must fail to
read the canary in `<state>/sandbox/`, fail to write next to it, and fail to reach the
verifier's loopback sentinel port. Only then does it write `ok <nonce>` and `exec` the
command, which inherits everything.

## What Linux can't do here

- **Old kernels.**
  - Landlock needs 5.13. The reduced level needs ABI 3 (6.2).
  - TCP rules need ABI 4 (6.7). Signal scoping needs ABI 6 (6.12).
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
- **The run's `.git`** stays read-only.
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
