# Linux sandbox for agent shell commands

**Issue:** #316 (Linear TAM-86)
**Crate:** `crates/tamma-sandbox` (`src/linux/`)
**Status:** backend built and tested; not wired into live runs yet.

At dial 75, Tamma lets a shell command run on its own when a static reading of the command
says it stays in the run folder. The sandbox enforces the same limits while the command
runs. Only when the sandbox is proven to have applied does the run set
`MatchContext::with_sandbox_verified(true)`, so `shell.run.sandboxed` (40) can cover
commands the command map can't fully read.

## Policy

| What | Rule |
| --- | --- |
| Writes | Only the run folder and its scratch folder (`Workspace::scratch_dir`, `<worktrees root>/scratch/<id>`, mode 0700). `TMPDIR` points at the scratch folder. |
| Read-only | `/usr`, `/bin`, `/sbin`, `/lib*`, `/etc`, `/opt`, `/nix`, and below home only `~/.nvm`, `~/.fnm`, `~/.local/share/fnm`, `~/.asdf`, `~/.local/share/mise`, `~/.rustup`, and `~/.cargo/{bin,registry,git,env,config.toml,config}`. `~/.cargo/credentials*` stays hidden. |
| Hidden | The rest of home, the state root (`~/.tamma`, except the run's own folders below it), and other apps' folders: `~/.t3`, `~/.claude*`, `~/.codex`, `~/.gemini`, `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/gh`, `~/.config/gcloud`, `~/.netrc`, `~/.docker`, `~/.kube`, `~/.password-store`, `~/.azure`, `~/.git-credentials`. |
| Secret files in the run folder | Found by name with `tamma-sensitive-paths` (for example `.env`, `*.pem`, `.ssh/`). At the full level each is covered by an empty read-only file or folder. At the reduced level they can't be hidden, so the spawn is refused (`secrets_in_run_folder`). |
| Network | None. Loopback to the run's own ports will go through the planned run-port proxy; until it exists there is no network at all. |

The policy is an allow-list. Nothing below an allowed folder can be taken away again, so
`Policy::resolve` refuses a run or scratch folder that is, or contains, home, the state
root, a denied folder or a system folder (`policy_exposes_denied`).

## Two levels

**Full** (`linux-bwrap`). `/usr/bin/bwrap` (only that path, never `PATH`; it must be
root-owned in root-owned folders nobody else can write to) builds new user, mount, pid,
network, IPC, UTS and cgroup namespaces. Only the folders above are mounted, `/` is
remounted read-only, and `--unshare-net` leaves only the sandbox's own loopback. The
trampoline then adds Landlock (best effort, as a second wall) and seccomp.

**Reduced** (`linux-landlock`). Used when bwrap is missing or can't create namespaces. The
trampoline applies Landlock with ABI 3 or newer as a hard requirement (ABI 3 handles
truncate, so read-only files can't be emptied) and the seccomp filter. Without a network
namespace, seccomp blocks every `socket()` call (a Unix socket such as Docker's or D-Bus's
would be a way out) and Landlock (ABI 4+) also denies TCP bind and connect. Without an IPC
namespace, System V IPC calls are blocked. Without a pid namespace, `/proc` is limited to the
command's own process folder and machine-wide files, so other processes' command lines
can't be read.

**Seccomp** (both levels) fails these with `EPERM`: `ptrace`, `process_vm_readv/writev`,
`pidfd_getfd`, `process_madvise`, every mount call (`mount`, `umount2`, `pivot_root`,
`chroot`, `move_mount`, `open_tree`, `fsopen`, `fsconfig`, `fsmount`, `fspick`,
`mount_setattr`), `unshare`, `setns`, `clone` with any namespace flag, `keyctl`,
`add_key`, `request_key`, `bpf`, `perf_event_open`, `userfaultfd`, `io_uring_*` (its
operations bypass seccomp), module and kexec loading, `reboot`, `swapon/off`, `acct`,
`syslog`, `quotactl`, `open_by_handle_at`, `name_to_handle_at`, `fanotify_init`,
`vhangup`, `iopl`/`ioperm`/`uselib` (x86-64), and the `TIOCSTI`/`TIOCLINUX` ioctls.
`clone3` fails with `ENOSYS` so libc falls back to `clone`, whose flags seccomp can see. On
x86-64 the x32 syscall table is refused, since x32 numbers would slip past the deny list.
Other architectures are killed by the arch check. CPUs other than x86-64 and arm64 are
unsupported.

## Verification: fail closed

Both checks must pass, or the spawn is not verified.

1. **Self-test at start-up** (`LinuxBackend::detect`). For each level, best first, a probe
   runs in the sandbox in a throw-away folder. It must read a marker and write a file in the
   run folder (so the probe really ran), and must fail to write outside, read a canary in
   `~/.ssh`, connect to a host loopback listener, and use `ptrace`. The first level that
   passes is kept. When none passes, `prepare` fails with `self_test_failed`.
2. **Per spawn.** The trampoline applies Landlock and seccomp, then reads back what the
   kernel says: `NoNewPrivs` and `Seccomp`/`Seccomp_filters` from `/proc/self/status`, the
   Landlock status and ABI, and `/proc/self/ns/*`. It writes one report line, with this
   spawn's nonce, to fd 3 and waits on fd 4. The host checks the report: NoNewPrivs, seccomp
   mode 2 with every filter, and at the full level every namespace different from the
   host's, or at the reduced level Landlock fully enforced with ABI 3 or newer. Only then
   does the host send `G`, and the trampoline `execve`s the command. On any failure (no
   report in time, bad nonce, a missing layer) the host kills the child before the command
   ran and returns `not_verified(<code>)`.

The caller then runs the command unconfined through the normal approval path, with
`sandbox_verified` false. All errors carry closed codes only (no paths or commands), so
they are safe for events and logs.

## What Linux can't do here

- **Old kernels.** Landlock needs Linux 5.13, and the reduced level needs ABI 3 (Linux 6.2).
  TCP rules need ABI 4 (6.7) and signal scoping ABI 6 (6.12). Below 6.2 only the full level
  can work.
- **Landlock not enabled.** Some distros build Landlock but leave it out of the boot `lsm=`
  list. Then only the full level can work.
- **Unprivileged user namespaces turned off.** Ubuntu 23.10 and later set
  `kernel.apparmor_restrict_unprivileged_userns=1`, which stops bwrap unless an AppArmor
  profile allows it. Debian's older `kernel.unprivileged_userns_clone=0`, `user.max_user_namespaces=0`
  (some RHEL setups), hardened kernels and Docker's default seccomp profile do the same.
  Tamma falls back to the reduced level.
- **Neither works** (old kernel and no user namespaces): nothing is verified, and every
  command goes through approvals as before.
- **Reduced-level gaps.** No pid namespace, so on kernels before 6.12 the command can still
  send signals to the user's other processes. Without `/proc/self` for child processes,
  tools that read their own `/proc/self/*` from a child process (not the first command)
  can fail. Hardlinks into the run folder that already existed before the run point at the
  same file wherever it lives (the sandbox can't make new ones that reach out).
- **Not covered by either level.** The sandbox doesn't strip environment variables; the
  launcher's environment rules still apply. Device files outside the small `/dev` list are
  closed. Open file descriptors the host passes on (stdin, stdout, stderr, or any
  descriptor opened without close-on-exec) stay usable inside; Rust opens everything
  close-on-exec.
- **Writes to home caches** (`~/.cache`, `~/.npm`) fail, and the toolchain folders are
  read-only, so package installs and `rustup` updates don't work inside the sandbox.
  Network is off anyway.
- **No `--die-with-parent`.** bwrap ties that to the spawning thread, which in an async
  runtime can exit while the command still runs. The run's own process management stops
  sandboxed commands.

## Using it

```rust
let backend = LinuxBackend::detect(trampoline); // once, at start-up
let policy = Policy::new(run_dir, scratch_dir, home, state_root);
let mut prepared = backend.prepare(&policy, &CommandSpec::new("/bin/sh", &run_dir).arg("-c").arg(cmd))?;
prepared.command_mut().stdout(Stdio::piped());
let spawned = prepared.spawn()?; // Err => run unconfined, sandbox_verified = false
ctx = ctx.with_sandbox_verified(spawned.sandbox_verified());
```

The trampoline is any binary that calls `tamma_sandbox::linux::trampoline::dispatch`
first thing in `main`: the `tamma-sandbox-exec` binary, or Tamma's own executable. It must
be an absolute path that only root or the user can change.

## Tests

`crates/tamma-sandbox/tests/linux_escapes.rs` (Linux only) runs every check at each level
the machine supports: writes via `..`, symlinks (left by the host and made by the command),
`/proc/self/root` and `/proc/self/cwd`, hardlinks to outside files and to the canary;
reading the canary and every other app's folder; secret files in the run folder; other
processes' command lines; network (probe and bash `/dev/tcp`); ptrace (`PTRACE_TRACEME` and
attaching to a host process); creating namespaces and mounts; and policy mistakes. CI runs
it twice: as the runner comes with `TAMMA_SANDBOX_REQUIRE=reduced`, then with bubblewrap
installed and user namespaces allowed with `TAMMA_SANDBOX_REQUIRE=full,reduced`, so a
missing level fails the job instead of skipping.
