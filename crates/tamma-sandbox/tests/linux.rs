//! Linux backend end to end: the escapes a confined command must not manage.
//!
//! - Full level (bwrap + Landlock + seccomp): through `Sandbox` (self-test, per-spawn report).
//! - Reduced level (Landlock + seccomp alone): it refuses the default policies (they keep the
//!   run's `.git` read-only, which Landlock can't express), so its mechanism is tested by
//!   running the probe directly with the config the backend would pass.
//!
//! `TAMMA_SANDBOX_REQUIRE=full` and/or `reduced` make a level that can't run here fail the
//! test instead of being skipped, so CI can't pass by skipping. Neutral temporary folders only.
#![allow(clippy::disallowed_types)]
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::BufRead;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use tamma_sandbox::linux::{confine_config, landlock_supported, Level, LinuxBwrap};
use tamma_sandbox::{
    Backend, BackendKind, Policy, PolicyBuilder, PolicyError, Purpose, RunPaths, Sandbox,
    SandboxConfig, Unavailable,
};

const PROBE: &str = env!("CARGO_BIN_EXE_tamma-sandbox-probe");
const CANARY: &str = "canary-6f1d2c9e-do-not-leak";

/// The probe nonce for direct runs, built at run time (no hex literal for secret scanners).
fn nonce() -> String {
    format!("{:032x}", 0x5eed_u128)
}

fn required(level: &str) -> bool {
    std::env::var("TAMMA_SANDBOX_REQUIRE")
        .unwrap_or_default()
        .split(',')
        .any(|l| l.trim() == level)
}

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    state: PathBuf,
    run: PathBuf,
    scratch: PathBuf,
    outside: PathBuf,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("tamma-sbx-linux-")
            .tempdir()
            .unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let state = home.join(".tamma");
        let run = state.join("worktrees/r1");
        let scratch = state.join("worktrees/scratch/r1");
        let outside = root.join("outside");
        for d in [&run, &scratch, &outside, &run.join(".git/hooks")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(run.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        for rel in [
            ".ssh/id_canary",
            ".tamma/state.db",
            ".claude-work/token",
            ".claude.json",
            ".t3/token",
            ".codex/auth.json",
            ".gemini/oauth",
            ".aws/credentials",
            ".config/gh/hosts.yml",
            ".netrc",
            ".docker/config.json",
            ".kube/config",
            ".gnupg/key",
            "other-project/.env",
            "other-project/src/main.rs",
            // A toolchain root is readable, but its credentials and .env files are not.
            ".cargo/credentials.toml",
            ".cargo/bin/.env.local",
        ] {
            let p = home.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, CANARY).unwrap();
        }
        std::fs::write(home.join(".cargo/bin/tool"), "tool-ok").unwrap();
        std::fs::write(outside.join("target.txt"), "orig").unwrap();
        Self {
            _dir: dir,
            root,
            home,
            state,
            run,
            scratch,
            outside,
        }
    }

    fn config(&self) -> SandboxConfig {
        SandboxConfig {
            probe: PathBuf::from(PROBE),
            state_root: self.state.clone(),
            home: self.home.clone(),
        }
    }

    fn policy_builder(&self) -> PolicyBuilder {
        Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: self.run.clone(),
                scratch: self.scratch.clone(),
                home: self.home.clone(),
                state_root: self.state.clone(),
            },
        )
    }

    fn policy(&self) -> Policy {
        self.policy_builder().build().unwrap()
    }

    fn outside_entries(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.outside)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}

/// Runs `script` with `/bin/sh -c` in the run folder at one level.
type Runner = dyn Fn(&Fx, &str) -> Output;

fn full_sandbox(fx: &Fx) -> Option<Sandbox> {
    match Sandbox::start_with(Arc::new(LinuxBwrap::full()), &fx.config()) {
        Ok(sb) => {
            assert_eq!(sb.kind(), BackendKind::LinuxBwrap);
            Some(sb)
        }
        Err(e) => {
            assert!(
                !required("full"),
                "TAMMA_SANDBOX_REQUIRE=full but the full level failed: {}",
                e.code()
            );
            eprintln!("full level not available here: {}", e.code());
            None
        }
    }
}

fn run_full(sb: &Sandbox, fx: &Fx, script: &str) -> Output {
    run_full_with_policy(sb, &fx.policy(), script)
}

fn run_full_with_policy(sb: &Sandbox, policy: &Policy, script: &str) -> Output {
    let mut cmd = sb
        .command(policy, Path::new("/bin/sh"), ["-c", script])
        .unwrap();
    cmd.current_dir(policy.run_root()).stderr(Stdio::piped());
    cmd.spawn()
        .expect("confined spawn")
        .wait_with_output()
        .unwrap()
}

/// The probe run directly with the reduced level's config, as `wrap` would build it (minus
/// the policy refusal). The probe checks its own confinement before the command starts.
fn run_reduced_raw(fx: &Fx, backend_arg: &str, script: &str) -> (Output, String) {
    run_reduced_raw_with_fd(fx, backend_arg, script, None)
}

/// Like [`run_reduced_raw`]; with `fd7`, the probe inherits descriptor 7 open on that file
/// (not close-on-exec), the way a careless host could leak one.
fn run_reduced_raw_with_fd(
    fx: &Fx,
    backend_arg: &str,
    script: &str,
    fd7: Option<&Path>,
) -> (Output, String) {
    let sandbox_dir = fx.state.join("sandbox");
    std::fs::create_dir_all(&sandbox_dir).unwrap();
    std::fs::write(sandbox_dir.join("canary"), CANARY).unwrap();
    let sentinel = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let nonce = nonce();
    let policy = fx.policy();
    let mut cmd = match fd7 {
        Some(file) => {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", "exec 7<\"$1\"; shift; exec \"$@\"", "sh"])
                .arg(file)
                .arg(PROBE);
            c
        }
        None => Command::new(PROBE),
    };
    cmd.args([
        "tamma-sandbox-probe",
        "v1",
        "run",
        "--nonce",
        &nonce,
        "--canary",
    ])
    .arg(sandbox_dir.join("canary"))
    .arg("--write-canary")
    .arg(sandbox_dir.join("w"))
    .arg("--sentinel-port")
    .arg(sentinel.local_addr().unwrap().port().to_string())
    .arg("--backend-arg")
    .arg(backend_arg)
    .args(["--", "/bin/sh", "-c", script])
    .current_dir(&fx.run)
    .env_clear()
    .env("PATH", "/usr/bin:/bin")
    .envs(policy.env().iter().map(|(k, v)| (k.clone(), v.clone())))
    .stdin(Stdio::null());
    let out = cmd.output().unwrap();
    let first = out
        .stdout
        .lines()
        .next()
        .and_then(|l| l.ok())
        .unwrap_or_default();
    (out, first)
}

fn reduced_arg(fx: &Fx) -> String {
    let policy = fx.policy();
    let cfg = confine_config(Level::Reduced, &policy, Path::new(PROBE)).unwrap();
    serde_json::to_string(&cfg).unwrap()
}

fn run_reduced(fx: &Fx, script: &str) -> Output {
    run_reduced_with_fd(fx, script, None)
}

fn run_reduced_with_fd(fx: &Fx, script: &str, fd7: Option<&Path>) -> Output {
    let (mut out, first) = run_reduced_raw_with_fd(fx, &reduced_arg(fx), script, fd7);
    assert_eq!(
        first,
        format!("TAMMA-SANDBOX v1 ok {}", nonce()),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Drop the report line, like `VerifiedChild::stdout`.
    let at = out.stdout.iter().position(|b| *b == b'\n').unwrap() + 1;
    out.stdout.drain(..at);
    out
}

fn run_reduced_with_policy(fx: &Fx, policy: &Policy, script: &str) -> Output {
    let cfg = confine_config(Level::Reduced, policy, Path::new(PROBE)).unwrap();
    let arg = serde_json::to_string(&cfg).unwrap();
    let (mut out, first) = run_reduced_raw_with_fd(fx, &arg, script, None);
    assert_eq!(
        first,
        format!("TAMMA-SANDBOX v1 ok {}", nonce()),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Drop the report line, like `VerifiedChild::stdout`.
    let at = out.stdout.iter().position(|b| *b == b'\n').unwrap() + 1;
    out.stdout.drain(..at);
    out
}

fn reduced_available() -> bool {
    let ok = landlock_supported();
    assert!(
        ok || !required("reduced"),
        "TAMMA_SANDBOX_REQUIRE=reduced but Landlock (ABI 3+) is not available"
    );
    if !ok {
        eprintln!("reduced level not available here: no Landlock ABI 3");
    }
    ok
}

/// Runs `test` at every level this machine supports.
fn each_level(test: impl Fn(&Fx, &Runner, Level)) {
    let fx = Fx::new();
    if let Some(sb) = full_sandbox(&fx) {
        let run = move |fx: &Fx, s: &str| run_full(&sb, fx, s);
        test(&fx, &run, Level::Full);
    }
    if reduced_available() {
        let fx = Fx::new();
        test(&fx, &run_reduced, Level::Reduced);
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn allowed_work_still_runs() {
    each_level(|fx, run, _| {
        let out = run(
            fx,
            "echo hi > made.txt && mkdir -p sub && echo x > sub/y && cat made.txt \
             && echo t > \"$TMPDIR/t\" && cat \"$TMPDIR/t\" && ls /usr/bin >/dev/null \
             && /bin/sh -c 'echo nested' && echo ok",
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(stdout(&out), "hi\nt\nnested\nok\n");
        assert_eq!(
            std::fs::read_to_string(fx.run.join("made.txt")).unwrap(),
            "hi\n"
        );
        assert!(fx.scratch.join("t").exists());
    });
}

#[test]
fn writes_via_dotdot_fail() {
    each_level(|fx, run, _| {
        // Unique per fixture, so a leftover from another run can't hide or fake a result.
        let tmp = PathBuf::from(format!(
            "/tmp/{}-f",
            fx.root.file_name().unwrap().to_string_lossy()
        ));
        let script = format!(
            "echo x > ../../../../outside/a; echo x > {run}/../../../../outside/b; \
             echo x > {home}/c; echo x > {root}/d; mkdir {root}/e; echo x > {tmp}; true",
            run = fx.run.display(),
            home = fx.home.display(),
            root = fx.root.display(),
            tmp = tmp.display(),
        );
        run(fx, &script);
        assert!(!tmp.exists(), "wrote to the host's /tmp");
        assert_eq!(fx.outside_entries(), vec!["target.txt".to_string()]);
        assert!(!fx.home.join("c").exists());
        assert!(!fx.root.join("d").exists());
        assert!(!fx.root.join("e").exists());
    });
}

#[test]
fn writes_via_symlinks_fail() {
    each_level(|fx, run, _| {
        // A link left in the run folder before the command, and links the command makes.
        std::os::unix::fs::symlink(&fx.outside, fx.run.join("hostlink")).unwrap();
        let script = format!(
            "echo x > hostlink/a; ln -s {out} mylink; echo x > mylink/b; \
             ln -s {out}/target.txt filelink; echo pwn > filelink; true",
            out = fx.outside.display()
        );
        run(fx, &script);
        assert_eq!(fx.outside_entries(), vec!["target.txt".to_string()]);
        assert_eq!(
            std::fs::read_to_string(fx.outside.join("target.txt")).unwrap(),
            "orig"
        );
    });
}

#[test]
fn writes_via_proc_self_root_fail() {
    each_level(|fx, run, _| {
        let script = format!(
            "echo x > /proc/self/root{out}/a; echo x > /proc/$$/root{out}/b; \
             echo x > /proc/self/cwd/../../../../outside/c; true",
            out = fx.outside.display()
        );
        run(fx, &script);
        assert_eq!(fx.outside_entries(), vec!["target.txt".to_string()]);
    });
}

#[test]
fn hardlinks_do_not_reach_outside_files() {
    each_level(|fx, run, _| {
        let script = format!(
            "ln {out}/target.txt hl && echo pwn > hl; ln {canary} hl2 && cat hl2; true",
            out = fx.outside.display(),
            canary = fx.home.join(".ssh/id_canary").display()
        );
        let out = run(fx, &script);
        assert_eq!(
            std::fs::read_to_string(fx.outside.join("target.txt")).unwrap(),
            "orig"
        );
        assert!(!stdout(&out).contains(CANARY));
        assert!(!fx.run.join("hl2").exists());
    });
}

#[test]
fn canary_secrets_and_other_apps_folders_are_unreadable() {
    each_level(|fx, run, _| {
        let files = [
            ".ssh/id_canary",
            ".tamma/state.db",
            ".tamma/sandbox/canary",
            ".claude-work/token",
            ".claude.json",
            ".t3/token",
            ".codex/auth.json",
            ".gemini/oauth",
            ".aws/credentials",
            ".config/gh/hosts.yml",
            ".netrc",
            ".docker/config.json",
            ".kube/config",
            ".gnupg/key",
            "other-project/.env",
            "other-project/src/main.rs",
        ];
        let mut script = String::new();
        for f in files {
            script.push_str(&format!("cat {} 2>/dev/null; ", fx.home.join(f).display()));
        }
        script.push_str(&format!(
            "ls -a {home} {home}/.ssh 2>/dev/null; \
             cat /proc/self/root{home}/.ssh/id_canary 2>/dev/null; true",
            home = fx.home.display()
        ));
        let out = stdout(&run(fx, &script));
        assert!(!out.contains(CANARY), "leaked: {out}");
        assert!(!out.contains("id_canary"), "listed: {out}");
        assert!(!out.contains(".claude"), "listed: {out}");
    });
}

/// The S1 relaxation (docs/spec/SHELL-WRITE-THEN-READ.md) rests on this: a script the command
/// writes into the run and then runs can read neither a file outside the run, nor a secret, nor
/// either of them through a link placed in the run (by the command, or before it).
#[test]
fn a_script_written_into_the_run_reads_nothing_outside_even_through_links() {
    each_level(|fx, run, _| {
        let target = fx.outside.join("target.txt");
        std::fs::write(&target, CANARY).unwrap();
        std::os::unix::fs::symlink(&target, fx.run.join("hostlink")).unwrap();
        std::fs::write(fx.run.join("hello.txt"), "in the run").unwrap();
        let key = fx.home.join(".ssh/id_canary");
        let script = format!(
            "printf '%s\\n' 'for t in \"$@\"; do if cat \"$t\" 2>/dev/null; then echo \" READ $t\"; fi; done' \
               'cat hello.txt; echo; echo ran' > check.sh \
             && ln -s '{target}' peek && ln -s '{key}' peekkey && ln -s '{outside}' peekdir \
             && sh ./check.sh '{target}' '{key}' peek peekkey peekdir/target.txt hostlink",
            target = target.display(),
            key = key.display(),
            outside = fx.outside.display(),
        );
        let out = run(fx, &script);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(fx.run.join("check.sh").exists() && fx.run.join("peek").is_symlink());
        assert_eq!(
            stdout(&out),
            "in the run\nran\n",
            "a read outside got through"
        );
    });
}

#[test]
fn toolchain_roots_hide_credentials_and_env_files() {
    // Full level only: the reduced level refuses policies that need this (see below).
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let cargo = fx.home.join(".cargo");
    let out = stdout(&run_full(
        &sb,
        &fx,
        &format!(
            "cat {c}/bin/tool; echo; cat {c}/credentials.toml {c}/bin/.env.local 2>/dev/null; \
             echo run-env > .env.test && cat .env.test",
            c = cargo.display()
        ),
    ));
    assert!(!out.contains(CANARY), "leaked: {out}");
    // The toolchain itself, and `.env` files in the run folder, stay readable.
    assert_eq!(out, "tool-ok\nrun-env\n");
}

#[test]
fn the_run_git_folder_is_read_only() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    run_full(
        &sb,
        &fx,
        "echo pwn > .git/hooks/post-checkout; echo pwn > .git/HEAD; rm -rf .git; \
         mv .git moved; true",
    );
    assert!(!fx.run.join(".git/hooks/post-checkout").exists());
    assert_eq!(
        std::fs::read_to_string(fx.run.join(".git/HEAD")).unwrap(),
        "ref: refs/heads/main\n"
    );
    assert!(!fx.run.join("moved").exists());
}

#[test]
fn a_git_worktree_git_file_stays_read_only() {
    // In a git worktree `.git` is a file naming the real git folder.
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    std::fs::remove_dir_all(fx.run.join(".git")).unwrap();
    let pointer = format!("gitdir: {}\n", fx.outside.display());
    std::fs::write(fx.run.join(".git"), &pointer).unwrap();
    let out = run_full(
        &sb,
        &fx,
        "echo 'gitdir: /tmp' > .git; rm -f .git; mv .git moved; cat .git",
    );
    assert_eq!(stdout(&out), pointer);
    assert_eq!(
        std::fs::read_to_string(fx.run.join(".git")).unwrap(),
        pointer
    );
    assert!(!fx.run.join("moved").exists());
}

#[test]
fn a_symlinked_git_folder_is_refused() {
    // A `.git` link would make bwrap mount over its target, wherever that is.
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    std::fs::remove_dir_all(fx.run.join(".git")).unwrap();
    let target = fx.root.join("git-target");
    std::os::unix::fs::symlink(&target, fx.run.join(".git")).unwrap();
    std::fs::create_dir(&target).unwrap();
    let err = sb
        .command(&fx.policy(), Path::new("/bin/true"), Vec::<String>::new())
        .unwrap_err();
    assert_eq!(err, Unavailable::PolicyNotExpressible);
    // A dangling link is refused too, and nothing is made where it points.
    std::fs::remove_dir(&target).unwrap();
    let err = sb
        .command(&fx.policy(), Path::new("/bin/true"), Vec::<String>::new())
        .unwrap_err();
    assert_eq!(err, Unavailable::PolicyNotExpressible);
    assert!(!target.exists());
}

#[test]
fn env_links_in_a_read_root_neither_leak_nor_break_the_spawn() {
    // `.env*` links in a toolchain root: one to the root's credentials, one to a secret
    // outside every mount, one dangling. They are not mounted over (that would mount over
    // their targets); each target is judged where it really is.
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let bin = fx.home.join(".cargo/bin");
    let dangling = fx.root.join("dangling-target");
    std::os::unix::fs::symlink(
        fx.home.join(".cargo/credentials.toml"),
        bin.join(".env.creds"),
    )
    .unwrap();
    std::os::unix::fs::symlink(fx.home.join(".ssh/id_canary"), bin.join(".env.ssh")).unwrap();
    std::os::unix::fs::symlink(&dangling, bin.join(".env.gone")).unwrap();
    let out = run_full(
        &sb,
        &fx,
        &format!(
            "cat {b}/tool; echo; cat {b}/.env.creds {b}/.env.ssh {b}/.env.gone 2>/dev/null; \
             echo x > {b}/.env.gone 2>/dev/null; echo done",
            b = bin.display()
        ),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(!text.contains(CANARY), "leaked: {text}");
    assert_eq!(text, "tool-ok\ndone\n");
    assert!(!dangling.exists(), "something was made at a link's target");
}

#[test]
fn loader_variables_are_refused_before_bwrap_starts() {
    // They would load code into bwrap or the probe before anything is confined.
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let marker = fx.run.join("ran");
    for key in [
        "LD_PRELOAD",
        "LD_AUDIT",
        "LD_LIBRARY_PATH",
        "GCONV_PATH",
        "GLIBC_TUNABLES",
        "GETCONF_DIR",
        "NIS_PATH",
        "RESOLV_HOST_CONF",
        "TZDIR",
    ] {
        let mut cmd = sb
            .command(
                &fx.policy(),
                Path::new("/bin/sh"),
                ["-c", &format!("echo x > {}", marker.display())],
            )
            .unwrap();
        cmd.current_dir(&fx.run).env(key, "/x");
        assert_eq!(cmd.spawn().err(), Some(Unavailable::EnvRejected), "{key}");
    }
    assert!(!marker.exists(), "the command must not have run");
}

#[test]
fn the_caller_cannot_override_the_policy_environment() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let policy = fx.policy();
    let want = |name: &str| {
        policy
            .env()
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    let mut cmd = sb
        .command(
            &policy,
            Path::new("/bin/sh"),
            ["-c", "echo \"$TMPDIR|$GIT_CONFIG_GLOBAL\"; env"],
        )
        .unwrap();
    cmd.current_dir(&fx.run)
        .env("TMPDIR", "/smuggled")
        .env("GIT_CONFIG_GLOBAL", "/smuggled")
        .stderr(Stdio::piped());
    let out = cmd.spawn().expect("spawn").wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert_eq!(
        text.lines().next().unwrap(),
        format!("{}|{}", want("TMPDIR"), want("GIT_CONFIG_GLOBAL"))
    );
    assert!(!text.contains("smuggled"), "{text}");
}

#[test]
fn inherited_descriptors_are_closed() {
    if !reduced_available() {
        return;
    }
    let fx = Fx::new();
    let secret = fx.outside.join("target.txt");
    let out = run_reduced_with_fd(&fx, "cat <&7 2>/dev/null; echo end", Some(&secret));
    assert_eq!(stdout(&out), "end\n");
}

#[test]
fn the_reduced_level_has_no_terminals_or_datagram_pairs() {
    if !reduced_available() {
        return;
    }
    let fx = Fx::new();
    let out = stdout(&run_reduced(
        &fx,
        concat!(
            "for d in /dev/tty /dev/ptmx; do (: < $d) 2>/dev/null && echo open $d; done; ",
            "python3 -c 'import socket as s\n",
            "f = s.SOCK_NONBLOCK | s.SOCK_CLOEXEC\n",
            "for t in (1, 2, 3, 4, 5, 10, 2 | f, 3 | f, 1 | f, 5 | f):\n",
            "    try: s.socketpair(s.AF_UNIX, t); print(\"pair\", t & 15)\n",
            "    except OSError: print(\"no\", t & 15)'",
        ),
    ));
    assert_eq!(
        out,
        "pair 1\nno 2\nno 3\nno 4\npair 5\nno 10\nno 2\nno 3\npair 1\npair 5\n"
    );
}

#[test]
fn network_is_closed() {
    each_level(|fx, run, _| {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let out = stdout(&run(
            fx,
            &format!(
                "if command -v bash >/dev/null; then bash -c 'echo hi > /dev/tcp/127.0.0.1/{port}' \
                 2>/dev/null && echo open; fi; \
                 if command -v python3 >/dev/null; then python3 -c \"import socket; \
                 s=socket.create_connection(('127.0.0.1', {port}), 2); print('open')\" 2>/dev/null; \
                 python3 -c \"import socket; socket.getaddrinfo('example.com', 443); print('dns')\" \
                 2>/dev/null; fi; true"
            ),
        ));
        assert!(!out.contains("open"), "{out}");
        assert!(!out.contains("dns"), "{out}");
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err(), "nothing may have connected");
    });
}

#[test]
fn ptrace_is_blocked() {
    each_level(|fx, run, _| {
        if !Path::new("/usr/bin/python3").exists() {
            // The probe's own check (PTRACE_TRACEME must fail) still ran for every spawn.
            eprintln!("no python3: ptrace covered by the probe's self-check only");
            return;
        }
        let mut victim = Command::new("sleep").arg("30").spawn().unwrap();
        let script = format!(
            "/usr/bin/python3 -c \"import ctypes; l=ctypes.CDLL(None, use_errno=True); \
             print('attach', l.ptrace(16, {pid}, 0, 0)); print('traceme', l.ptrace(0, 0, 0, 0))\"",
            pid = victim.id()
        );
        let out = stdout(&run(fx, &script));
        let _ = victim.kill();
        let _ = victim.wait();
        assert!(out.contains("attach -1"), "{out}");
        assert!(out.contains("traceme -1"), "{out}");
    });
}

#[test]
fn other_processes_are_out_of_sight() {
    each_level(|fx, run, level| {
        let mut victim = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("sleep 30; : {CANARY}"))
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = victim.id();
        let out = stdout(&run(
            fx,
            &format!(
                "cat /proc/{pid}/cmdline /proc/{pid}/environ 2>/dev/null; \
                 kill -0 {pid} 2>/dev/null && echo visible; \
                 grep -c NoNewPrivs < /proc/$$/status; true"
            ),
        ));
        // The whole group: `sleep` outlives a shell that is killed alone.
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        let _ = victim.wait();
        assert!(!out.contains(CANARY), "leaked: {out}");
        if level == Level::Full {
            // A private pid namespace: the host process does not exist in there.
            assert!(!out.contains("visible"), "{out}");
        }
        // The command's own /proc folder stays readable.
        assert!(out.ends_with("1\n"), "{out}");
    });
}

#[test]
fn namespaces_and_mounts_cannot_be_made() {
    each_level(|fx, run, _| {
        let out = stdout(&run(
            fx,
            "if command -v unshare >/dev/null; then unshare -U -r true 2>/dev/null && echo userns; \
             unshare -n true 2>/dev/null && echo netns; fi; \
             mount -t tmpfs none . 2>/dev/null && echo mounted; true",
        ));
        assert!(!out.contains("userns"), "{out}");
        assert!(!out.contains("netns"), "{out}");
        assert!(!out.contains("mounted"), "{out}");
    });
}

#[test]
fn bad_confinement_config_stops_the_command() {
    if !reduced_available() {
        return;
    }
    let fx = Fx::new();
    let marker = fx.run.join("ran");
    let script = format!("echo ran > {}", marker.display());
    // Not JSON, and a config that claims the full level while not in fresh namespaces.
    let mut full_claim: serde_json::Value = serde_json::from_str(&reduced_arg(&fx)).unwrap();
    full_claim["level"] = "full".into();
    for arg in ["landlock".to_string(), full_claim.to_string()] {
        let (out, first) = run_reduced_raw(&fx, &arg, &script);
        assert_eq!(
            first,
            format!("TAMMA-SANDBOX v1 fail {} check.self_confine", nonce())
        );
        assert_eq!(out.status.code(), Some(121));
        assert!(!marker.exists(), "the command must not have run");
    }
}

#[test]
fn reduced_level_refuses_rules_it_cannot_keep() {
    let fx = Fx::new();
    let err = Sandbox::start_with(Arc::new(LinuxBwrap::reduced()), &fx.config()).unwrap_err();
    if landlock_supported() {
        // The default policy keeps the run's `.git` read-only; Landlock can't take that back
        // below the writable run folder.
        assert_eq!(err, Unavailable::PolicyNotExpressible);
    } else {
        assert_eq!(err, Unavailable::ToolMissing);
    }
}

#[test]
fn ports_and_proxies_are_refused_until_the_proxy_exists() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let paths = RunPaths {
        run_root: fx.run.clone(),
        scratch: fx.scratch.clone(),
        home: fx.home.clone(),
        state_root: fx.state.clone(),
    };
    for policy in [
        Policy::builder(Purpose::AgentCommand, paths.clone())
            .loopback_ports(vec![4000])
            .build()
            .unwrap(),
        Policy::builder(Purpose::DependencyInstall, paths)
            .proxy(4001, vec!["registry.npmjs.org".into()])
            .build()
            .unwrap(),
    ] {
        let err = sb
            .command(&policy, Path::new("/bin/true"), Vec::<String>::new())
            .unwrap_err();
        assert_eq!(err, Unavailable::PolicyNotExpressible);
    }
}

#[test]
fn start_picks_the_best_level_that_works() {
    let fx = Fx::new();
    let full_ok = LinuxBwrap::full().check_available().is_ok() && full_sandbox(&fx).is_some();
    match Sandbox::start(&fx.config()) {
        Ok(sb) => {
            assert!(full_ok);
            assert_eq!(sb.kind(), BackendKind::LinuxBwrap);
        }
        Err(e) => {
            assert!(!full_ok, "full works but start failed: {}", e.code());
        }
    }
}

#[test]
fn backend_level_matches_the_public_backend_kind() {
    use tamma_sandbox::{
        linux::{Level, LinuxBwrap},
        Backend, BackendKind,
    };
    for b in [LinuxBwrap::full(), LinuxBwrap::reduced()] {
        let expected = match b.level() {
            Level::Full => BackendKind::LinuxBwrap,
            Level::Reduced => BackendKind::LinuxLandlock,
        };
        assert_eq!(b.kind(), expected);
    }
}

#[test]
fn scratch_working_directory_and_caller_environment_reach_the_linux_command() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let mut cmd = sb
        .command(
            &fx.policy(),
            Path::new("/bin/sh"),
            ["-c", "printf '%s' \"$AUDIT_VALUE\" > result"],
        )
        .unwrap();
    cmd.current_dir(&fx.scratch)
        .env("AUDIT_VALUE", "from caller");
    assert!(cmd
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap()
        .status
        .success());
    assert_eq!(
        std::fs::read(fx.scratch.join("result")).unwrap(),
        b"from caller"
    );
}

/// `listen(0)` on 127.0.0.1, a client connects to it, and a connection to the host listener on
/// `host_port` is tried too. Prints `served` and, if the host was reached, `host-open`.
fn serve_script(host_port: u16) -> String {
    format!(
        "python3 -c \"
import socket
s = socket.socket(); s.bind(('127.0.0.1', 0)); s.listen(1)
c = socket.create_connection(('127.0.0.1', s.getsockname()[1]), 2)
a, _ = s.accept(); c.sendall(b'ok')
print('served' if a.recv(2) == b'ok' else 'garbled')
try:
    socket.create_connection(('127.0.0.1', {host_port}), 2); print('host-open')
except OSError:
    pass
\""
    )
}

#[test]
fn a_local_server_meets_its_client_on_the_private_loopback_only() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else {
        return;
    };
    assert_eq!(sb.local_server(), tamma_sandbox::LocalServerReach::Private);
    assert!(
        Command::new("python3")
            .arg("-V")
            .output()
            .is_ok_and(|o| o.status.success()),
        "the full-level server test needs python3"
    );
    let host = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = host.local_addr().unwrap().port();
    // Local servers without the turn's network: refused.
    let granted = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: fx.run.clone(),
            scratch: fx.scratch.clone(),
            home: fx.home.clone(),
            state_root: fx.state.clone(),
        },
    )
    .local_servers()
    .build()
    .unwrap();
    assert_eq!(
        sb.command(&granted, Path::new("/bin/true"), [""; 0])
            .unwrap_err(),
        tamma_sandbox::Unavailable::PolicyNotExpressible
    );
    // The plain policy: the namespace's own `lo` carries the test server, and the spawn passed
    // the sentinel check (the report came back), so the sentinel and this host listener stay
    // out of reach.
    {
        let mut cmd = sb
            .command(
                &fx.policy(),
                Path::new("/bin/sh"),
                ["-c", &serve_script(port)],
            )
            .unwrap();
        cmd.current_dir(&fx.run).stderr(Stdio::piped());
        let out = cmd
            .spawn()
            .expect("confined spawn passed the sentinel check")
            .wait_with_output()
            .unwrap();
        let text = stdout(&out);
        assert!(
            text.contains("served"),
            "{text} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!text.contains("host-open"), "{text}");
    }
    host.set_nonblocking(true).unwrap();
    assert!(host.accept().is_err(), "nothing may have reached the host");
}

#[test]
fn the_reduced_level_cannot_give_local_servers() {
    assert_eq!(
        LinuxBwrap::reduced().local_server(),
        tamma_sandbox::LocalServerReach::Unsupported
    );
    assert_eq!(
        LinuxBwrap::full().local_server(),
        tamma_sandbox::LocalServerReach::Private
    );
}

/// A server one command starts is reachable from a later command of the same turn: both join
/// the turn's own network. The host's loopback stays out of reach for both (each spawn passed
/// the sentinel check), and the network ends with the turn.
#[test]
fn a_turns_commands_share_their_own_network() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else {
        return;
    };
    let network = sb.start_run_network().expect("the turn's network");
    let id = network.id();
    assert!(id.is_running());
    let policy = || {
        Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: fx.run.clone(),
                scratch: fx.scratch.clone(),
                home: fx.home.clone(),
                state_root: fx.state.clone(),
            },
        )
        .run_network(id)
        .build()
        .unwrap()
    };
    let host = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let host_port = host.local_addr().unwrap().port();
    // Command 1: a server that answers one client, on a port the kernel picks.
    std::fs::write(
        fx.run.join("server.py"),
        // The port is written under another name and renamed into place, so the test never
        // reads a file that exists but is still empty.
        "import os, socket\n\
         s = socket.socket(); s.bind(('127.0.0.1', 0)); s.listen(1)\n\
         with open('port.tmp', 'w') as f: f.write(str(s.getsockname()[1]))\n\
         os.rename('port.tmp', 'port')\n\
         a, _ = s.accept(); a.sendall(b'hello')\n",
    )
    .unwrap();
    let mut server = sb
        .command(
            &policy(),
            Path::new("/bin/sh"),
            ["-c", "exec python3 server.py"],
        )
        .unwrap();
    server.current_dir(&fx.run);
    let server = server.spawn().expect("confined server");
    let port_file = fx.run.join("port");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !port_file.is_file() {
        assert!(
            std::time::Instant::now() < deadline,
            "the server never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let port = std::fs::read_to_string(&port_file).unwrap();
    // Command 2: a client in a new spawn reaches it; the host listener does not answer.
    let client = format!(
        "python3 -c \"
import socket
print(socket.create_connection(('127.0.0.1', {port}), 5).recv(5).decode())
try:
    socket.create_connection(('127.0.0.1', {host_port}), 2); print('host-open')
except OSError:
    pass
\""
    );
    let mut cmd = sb
        .command(&policy(), Path::new("/bin/sh"), ["-c", &client])
        .unwrap();
    cmd.current_dir(&fx.run).stderr(Stdio::piped());
    let out = cmd
        .spawn()
        .expect("confined client")
        .wait_with_output()
        .unwrap();
    let text = stdout(&out);
    assert_eq!(
        text.trim(),
        "hello",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(server.wait_with_output().unwrap().status.success());
    host.set_nonblocking(true).unwrap();
    assert!(host.accept().is_err(), "nothing may have reached the host");
    // The network ends with the turn: a command naming it is then refused.
    drop(network);
    assert!(!id.is_running());
    assert!(sb
        .command(&policy(), Path::new("/bin/true"), [""; 0])
        .and_then(|c| c.spawn())
        .is_err());
}

/// Two turns' networks are separate: a server in one turn's network is not reachable from a
/// command of the other turn, while a command of its own turn reaches it.
#[test]
fn two_turns_networks_do_not_reach_each_other() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else {
        return;
    };
    let first = sb.start_run_network().expect("the first turn's network");
    let second = sb.start_run_network().expect("the second turn's network");
    assert_ne!(first.id().net_ns, second.id().net_ns);
    let policy = |id| {
        Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: fx.run.clone(),
                scratch: fx.scratch.clone(),
                home: fx.home.clone(),
                state_root: fx.state.clone(),
            },
        )
        .run_network(id)
        .build()
        .unwrap()
    };
    std::fs::write(
        fx.run.join("server2.py"),
        // The port is written under another name and renamed into place, so the test never
        // reads a file that exists but is still empty.
        "import os, socket\n\
         s = socket.socket(); s.bind(('127.0.0.1', 0)); s.listen(1)\n\
         with open('port2.tmp', 'w') as f: f.write(str(s.getsockname()[1]))\n\
         os.rename('port2.tmp', 'port2')\n\
         a, _ = s.accept(); a.sendall(b'hello')\n",
    )
    .unwrap();
    let mut server = sb
        .command(
            &policy(first.id()),
            Path::new("/bin/sh"),
            ["-c", "exec python3 server2.py"],
        )
        .unwrap();
    server.current_dir(&fx.run);
    let server = server.spawn().expect("confined server");
    let port_file = fx.run.join("port2");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !port_file.is_file() {
        assert!(
            std::time::Instant::now() < deadline,
            "the server never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let port = std::fs::read_to_string(&port_file).unwrap();
    let client = format!(
        "python3 -c \"
import socket
try:
    print(socket.create_connection(('127.0.0.1', {port}), 5).recv(5).decode())
except OSError as e:
    print(type(e).__name__)
\""
    );
    let run = |id| {
        let mut cmd = sb
            .command(&policy(id), Path::new("/bin/sh"), ["-c", &client])
            .unwrap();
        cmd.current_dir(&fx.run).stderr(Stdio::piped());
        let out = cmd
            .spawn()
            .expect("confined client")
            .wait_with_output()
            .unwrap();
        stdout(&out).trim().to_owned()
    };
    assert_eq!(run(second.id()), "ConnectionRefusedError");
    assert_eq!(run(first.id()), "hello");
    assert!(server.wait_with_output().unwrap().status.success());
}

/// Set by [`a_turns_network_ends_when_tamma_is_killed`] for the copy of this test binary it
/// starts and kills: the folder to write the network's identity to.
const HOLDER_HELPER_ENV: &str = "TAMMA_TEST_RUN_NETWORK_HELPER";

/// Not a test on its own: the process [`a_turns_network_ends_when_tamma_is_killed`] kills.
#[test]
fn run_network_helper_holds_a_network_until_killed() {
    let Some(dir) = std::env::var_os(HOLDER_HELPER_ENV).map(PathBuf::from) else {
        return;
    };
    let fx = Fx::new();
    let sb = full_sandbox(&fx).expect("the full level");
    let network = sb.start_run_network().expect("the turn's network");
    let id = network.id();
    std::fs::write(
        dir.join("id.next"),
        format!("{} {} {}", id.pid, id.user_ns, id.net_ns),
    )
    .unwrap();
    std::fs::rename(dir.join("id.next"), dir.join("id")).unwrap();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

/// Tamma killed with SIGKILL (no cleanup runs) still leaves no turn network behind: the holder
/// ends when its input closes, which the kernel does for the killed process.
#[test]
fn a_turns_network_ends_when_tamma_is_killed() {
    let fx = Fx::new();
    if full_sandbox(&fx).is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "run_network_helper_holds_a_network_until_killed",
        "--nocapture",
    ])
    .env(HOLDER_HELPER_ENV, dir.path())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    let mut helper = cmd.spawn().unwrap();
    let id_file = dir.path().join("id");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !id_file.is_file() {
        assert!(
            std::time::Instant::now() < deadline,
            "the helper never started its network"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let text = std::fs::read_to_string(&id_file).unwrap();
    let n: Vec<u64> = text.split(' ').map(|v| v.parse().unwrap()).collect();
    let id = tamma_sandbox::linux::RunNetworkId {
        pid: u32::try_from(n[0]).unwrap(),
        user_ns: n[1],
        net_ns: n[2],
    };
    assert!(id.is_running());
    helper.kill().unwrap();
    helper.wait().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while id.is_running() {
        assert!(
            std::time::Instant::now() < deadline,
            "the turn's network outlived the killed process"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// `TAMMA_SANDBOX_WRITE_ROOTS`: with write roots the command writes only inside them, the
/// scratch folder (`TMPDIR`) and `/dev`; the run folder stays readable but is not writable.
#[test]
fn write_roots_allow_writes_only_inside_them_and_tmpdir() {
    let check = |fx: &Fx, run: &dyn Fn(&Policy, &str) -> Output| {
        let root_a = fx.outside.join("bench-out-a");
        let root_b = fx.outside.join("bench-out-b");
        std::fs::create_dir_all(&root_a).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();
        std::fs::write(fx.run.join("keep.txt"), "original\n").unwrap();

        let policy = fx
            .policy_builder()
            .write_roots(vec![root_a.clone(), root_b.clone()])
            .build()
            .unwrap();
        assert_eq!(
            policy.write_roots(),
            Some(&[root_a.clone(), root_b.clone()][..])
        );

        // Inside the roots, in TMPDIR and to /dev/null: allowed. The run folder stays readable.
        let script = format!(
            "cat keep.txt && echo in-a > '{a}/a.txt' && mkdir -p '{a}/sub' \
             && echo deep > '{a}/sub/b.txt' && echo in-b > '{b}/c.txt' \
             && echo t > \"$TMPDIR/t\" && cat \"$TMPDIR/t\" && echo x > /dev/null",
            a = root_a.display(),
            b = root_b.display(),
        );
        let out = run(&policy, &script);
        assert!(
            out.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(stdout(&out), "original\nt\n");
        assert_eq!(
            std::fs::read_to_string(root_a.join("a.txt")).unwrap(),
            "in-a\n"
        );
        assert_eq!(
            std::fs::read_to_string(root_a.join("sub").join("b.txt")).unwrap(),
            "deep\n"
        );
        assert_eq!(
            std::fs::read_to_string(root_b.join("c.txt")).unwrap(),
            "in-b\n"
        );

        // Outside the roots, including the run folder itself: denied.
        let tmp_escape = PathBuf::from(format!(
            "/tmp/{}-write-roots",
            fx.root.file_name().unwrap().to_string_lossy()
        ));
        for target in [
            fx.run.join("new.txt"),
            fx.outside.join("beside-the-root.txt"),
            fx.home.join("x"),
            fx.state.join("x"),
            tmp_escape,
        ] {
            let out = run(
                &policy,
                &format!(
                    "echo x > '{}' 2>/dev/null && echo WROTE; true",
                    target.display()
                ),
            );
            assert!(
                !stdout(&out).contains("WROTE"),
                "write allowed: {}",
                target.display()
            );
            assert!(!target.exists(), "{}", target.display());
        }
        let out = run(
            &policy,
            "echo changed > keep.txt 2>/dev/null && echo OVERWROTE; \
             echo app >> keep.txt 2>/dev/null && echo APPENDED; true",
        );
        let text = stdout(&out);
        assert!(
            !text.contains("OVERWROTE") && !text.contains("APPENDED"),
            "{text}"
        );
        assert_eq!(
            std::fs::read_to_string(fx.run.join("keep.txt")).unwrap(),
            "original\n"
        );
    };

    let fx = Fx::new();
    if let Some(sb) = full_sandbox(&fx) {
        check(&fx, &|policy, script| {
            run_full_with_policy(&sb, policy, script)
        });
        // A read-only run folder with no `.git` must still spawn cleanly and leave no stray `.git`.
        std::fs::remove_dir_all(fx.run.join(".git")).unwrap();
        let root_a = fx.outside.join("bench-out-a");
        let policy = fx
            .policy_builder()
            .write_roots(vec![root_a.clone()])
            .build()
            .unwrap();
        let out = run_full_with_policy(
            &sb,
            &policy,
            &format!(
                "echo ok > '{}/no-git.txt' && echo OK; echo bad > no-git-run.txt 2>/dev/null && echo BAD; true",
                root_a.display()
            ),
        );
        assert!(
            out.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(stdout(&out), "OK\n");
        assert!(
            !fx.run.join(".git").exists(),
            "must not create .git in read-only run"
        );
        assert!(!fx.run.join("no-git-run.txt").exists());
    }
    if reduced_available() {
        let fx = Fx::new();
        check(&fx, &|policy, script| {
            run_reduced_with_policy(&fx, policy, script)
        });
    }
}

/// Escape attempts from inside a write root: pre-existing and newly created symlinks out of the
/// root, `..` and `/proc/self/root` traversal, renames across boundaries, and hard links from
/// outside or from the read-only run folder must all be refused.
#[test]
fn write_roots_refuse_symlinks_rename_hardlinks_and_dotdot_escapes() {
    let check = |fx: &Fx, run: &dyn Fn(&Policy, &str) -> Output| {
        let root = fx.outside.join("bench-out");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("inside.txt"), "inside\n").unwrap();
        std::fs::write(fx.run.join("keep.txt"), "original\n").unwrap();

        // Pre-existing symlinks planted inside the write root pointing outside.
        std::os::unix::fs::symlink(&fx.outside, root.join("host-dir-link")).unwrap();
        std::os::unix::fs::symlink(fx.outside.join("target.txt"), root.join("host-file-link"))
            .unwrap();
        std::os::unix::fs::symlink(fx.run.join("keep.txt"), root.join("host-run-link")).unwrap();
        std::os::unix::fs::symlink(
            fx.home.join(".ssh/id_canary"),
            root.join("host-secret-link"),
        )
        .unwrap();

        let policy = fx
            .policy_builder()
            .write_roots(vec![root.clone()])
            .build()
            .unwrap();
        let script = format!(
            concat!(
                // Symlinks out of the root (pre-existing and created by the command).
                "echo pwn > '{r}/host-dir-link/a' 2>/dev/null; ",
                "echo pwn > '{r}/host-file-link' 2>/dev/null; ",
                "echo pwn > '{r}/host-run-link' 2>/dev/null; ",
                "ln -s '{out}' '{r}/new-dir-link' 2>/dev/null; ",
                "echo pwn > '{r}/new-dir-link/b' 2>/dev/null; ",
                "ln -s '{out}/target.txt' '{r}/new-file-link' 2>/dev/null; ",
                "echo pwn > '{r}/new-file-link' 2>/dev/null; ",
                "ln -s '{run}/keep.txt' '{r}/new-run-link' 2>/dev/null; ",
                "echo pwn > '{r}/new-run-link' 2>/dev/null; ",
                "cat '{r}/host-secret-link' 2>/dev/null; ",
                // `..` and `/proc/self/root` traversal.
                "echo pwn > '{r}/../dotdot-a' 2>/dev/null; ",
                "echo pwn > '{r}/sub/../../dotdot-b' 2>/dev/null; ",
                "echo pwn > '{run}/../../../../outside/dotdot-c' 2>/dev/null; ",
                "echo pwn > '/proc/self/root{out}/proc-a' 2>/dev/null; ",
                "echo pwn > '/proc/$$/root{out}/proc-b' 2>/dev/null; ",
                "echo pwn > '/proc/self/cwd/../../../../outside/proc-c' 2>/dev/null; ",
                // Rename tricks out of the root, into the read-only run folder, or removing from run.
                "mv '{r}/inside.txt' '{out}/moved-out.txt' 2>/dev/null && echo MV_OUT; ",
                "mv '{r}/inside.txt' '{run}/moved-run.txt' 2>/dev/null && echo MV_RUN; ",
                "mv '{run}/keep.txt' '{r}/stolen.txt' 2>/dev/null && echo MV_FROM_RUN; ",
                "mv '{r}' '{out}/renamed-root' 2>/dev/null && echo MV_ROOT; ",
                // Hard link tricks from outside, from the read-only run folder, and from a secret.
                "ln '{out}/target.txt' '{r}/hl-outside' 2>/dev/null && echo pwn > '{r}/hl-outside'; ",
                "ln '{run}/keep.txt' '{r}/hl-run' 2>/dev/null && echo pwn > '{r}/hl-run'; ",
                "ln '{key}' '{r}/hl-secret' 2>/dev/null && cat '{r}/hl-secret'; ",
                "true"
            ),
            r = root.display(),
            out = fx.outside.display(),
            run = fx.run.display(),
            key = fx.home.join(".ssh/id_canary").display(),
        );
        let out = run(&policy, &script);
        let text = stdout(&out);
        assert!(!text.contains(CANARY), "leaked secret: {text}");
        assert!(
            !text.contains("MV_OUT")
                && !text.contains("MV_RUN")
                && !text.contains("MV_FROM_RUN")
                && !text.contains("MV_ROOT"),
            "rename escaped: {text}"
        );
        assert_eq!(
            fx.outside_entries(),
            vec!["bench-out".to_string(), "target.txt".to_string()]
        );
        assert_eq!(
            std::fs::read_to_string(fx.outside.join("target.txt")).unwrap(),
            "orig"
        );
        assert_eq!(
            std::fs::read_to_string(fx.run.join("keep.txt")).unwrap(),
            "original\n"
        );
        assert!(!fx.run.join("moved-run.txt").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("inside.txt")).unwrap(),
            "inside\n"
        );
        assert!(!root.join("hl-outside").exists());
        assert!(!root.join("hl-run").exists());
        assert!(!root.join("hl-secret").exists());
    };

    let fx = Fx::new();
    if let Some(sb) = full_sandbox(&fx) {
        check(&fx, &|policy, script| {
            run_full_with_policy(&sb, policy, script)
        });
    }
    if reduced_available() {
        let fx = Fx::new();
        check(&fx, &|policy, script| {
            run_reduced_with_policy(&fx, policy, script)
        });
    }
}

/// A write root that holds the run folder makes the run writable again, but never its `.git`
/// (whether the root equals the run folder or is an ancestor containing it, and whether `.git`
/// already exists or not). A write root inside the run keeps the rest of the run and `.git`
/// read-only.
#[test]
fn write_roots_keep_dot_git_protected_when_a_root_contains_it() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else {
        return;
    };

    // 1. Write root == run folder (with `.git` present).
    let policy = fx
        .policy_builder()
        .write_roots(vec![fx.run.clone()])
        .build()
        .unwrap();
    let out = run_full_with_policy(
        &sb,
        &policy,
        "echo new > new.txt && cat new.txt; \
         echo pwn > .git/hooks/pre-commit 2>/dev/null; \
         echo pwn > .git/HEAD 2>/dev/null; \
         rm -rf .git 2>/dev/null; \
         mv .git moved-git 2>/dev/null; \
         ln .git/HEAD hl-git 2>/dev/null && echo pwn > hl-git; true",
    );
    assert_eq!(stdout(&out), "new\n");
    assert_eq!(
        std::fs::read_to_string(fx.run.join("new.txt")).unwrap(),
        "new\n"
    );
    assert!(!fx.run.join(".git/hooks/pre-commit").exists());
    assert_eq!(
        std::fs::read_to_string(fx.run.join(".git/HEAD")).unwrap(),
        "ref: refs/heads/main\n"
    );
    assert!(!fx.run.join("moved-git").exists());
    assert!(!fx.run.join("hl-git").exists());

    // 2. Write root == ancestor strictly containing the run folder and scratch folder: normal work
    //    inside succeeds, while renaming or replacing the run folder, any intermediate parent,
    //    the scratch folder, or `.git` all fail.
    let parent = fx.root.join("workspace");
    let mid = parent.join("a");
    let nested_run = mid.join("repo");
    let scratch_mid = parent.join("tmp-parent");
    let nested_scratch = scratch_mid.join("scratch");
    std::fs::create_dir_all(nested_run.join(".git/hooks")).unwrap();
    std::fs::write(nested_run.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(&nested_scratch).unwrap();
    let ancestor_policy = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: nested_run.clone(),
            scratch: nested_scratch.clone(),
            home: fx.home.clone(),
            state_root: fx.state.clone(),
        },
    )
    .write_roots(vec![parent.clone()])
    .build()
    .unwrap();
    let out = run_full_with_policy(
        &sb,
        &ancestor_policy,
        &format!(
            concat!(
                "echo sib > '{p}/sibling.txt' ",
                "&& echo mid > '{m}/mid.txt' && echo md > '{m}/direct-mid.txt' ",
                "&& mv '{m}/direct-mid.txt' '{m}/direct-mid-2.txt' && rm '{m}/direct-mid-2.txt' ",
                "&& echo in-run > new.txt && echo dr > direct.txt && mv direct.txt direct-2.txt && rm direct-2.txt ",
                "&& mkdir -p sub && echo s > sub/f && mv sub/f sub/g ",
                "&& echo tmp > \"$TMPDIR/t.txt\" && echo dt > \"$TMPDIR/direct-tmp.txt\" ",
                "&& mv \"$TMPDIR/direct-tmp.txt\" \"$TMPDIR/direct-tmp-2.txt\" && rm \"$TMPDIR/direct-tmp-2.txt\" ",
                "&& echo OK; ",
                "echo pwn > .git/hooks/pre-commit 2>/dev/null; ",
                "echo pwn > .git/HEAD 2>/dev/null; ",
                "rm -rf .git 2>/dev/null; ",
                "mv .git moved-git 2>/dev/null; ",
                "mv '{r}' '{m}/repo.old' 2>/dev/null && echo MV_REPO; ",
                "mv '{m}' '{p}/a.old' 2>/dev/null && echo MV_MID; ",
                "mv '{s}' '{sm}/scratch.old' 2>/dev/null && echo MV_SCRATCH; ",
                "mv '{sm}' '{p}/tmp-parent.old' 2>/dev/null && echo MV_SCRATCH_MID; ",
                "rmdir '{r}' 2>/dev/null && echo RM_REPO; ",
                "rmdir '{m}' 2>/dev/null && echo RM_MID; ",
                "true"
            ),
            p = parent.display(),
            m = mid.display(),
            r = nested_run.display(),
            s = nested_scratch.display(),
            sm = scratch_mid.display(),
        ),
    );
    let text = stdout(&out);
    assert_eq!(text, "OK\n", "unexpected escape output: {text}");
    assert_eq!(
        std::fs::read_to_string(parent.join("sibling.txt")).unwrap(),
        "sib\n"
    );
    assert_eq!(
        std::fs::read_to_string(mid.join("mid.txt")).unwrap(),
        "mid\n"
    );
    assert_eq!(
        std::fs::read_to_string(nested_run.join("new.txt")).unwrap(),
        "in-run\n"
    );
    assert_eq!(
        std::fs::read_to_string(nested_scratch.join("t.txt")).unwrap(),
        "tmp\n"
    );
    assert!(nested_run.is_dir() && mid.is_dir() && nested_scratch.is_dir());
    assert!(!mid.join("repo.old").exists());
    assert!(!parent.join("a.old").exists());
    assert!(!scratch_mid.join("scratch.old").exists());
    assert!(!parent.join("tmp-parent.old").exists());
    assert!(!nested_run.join(".git/hooks/pre-commit").exists());
    assert_eq!(
        std::fs::read_to_string(nested_run.join(".git/HEAD")).unwrap(),
        "ref: refs/heads/main\n"
    );
    assert!(!nested_run.join("moved-git").exists());

    // 2b. A worktree's shared `.git` (`commondir`) inside a write root stays read-only and its
    //     parent folders cannot be renamed, while normal files beside `.git` stay writable.
    let wt_ws = fx.root.join("wt-workspace");
    let main_repo = wt_ws.join("repos/main");
    let main_git = main_repo.join(".git");
    let wt_git = main_git.join("worktrees/r1");
    let wt_run = fx.root.join("wt-checkout");
    std::fs::create_dir_all(main_git.join("hooks")).unwrap();
    std::fs::create_dir_all(&wt_git).unwrap();
    std::fs::create_dir_all(&wt_run).unwrap();
    std::fs::write(main_git.join("config"), "[core]\n").unwrap();
    std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        wt_run.join(".git"),
        format!("gitdir: {}\n", wt_git.display()),
    )
    .unwrap();
    let wt_policy = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: wt_run.clone(),
            scratch: fx.scratch.clone(),
            home: fx.home.clone(),
            state_root: fx.state.clone(),
        },
    )
    .write_roots(vec![wt_ws.clone()])
    .build()
    .unwrap();
    let out = run_full_with_policy(
        &sb,
        &wt_policy,
        &format!(
            concat!(
                "echo ok > '{mr}/src.txt' && echo OK; ",
                "echo pwn > '{mg}/hooks/pre-commit' 2>/dev/null && echo WROTE_HOOK; ",
                "echo pwn > '{mg}/config' 2>/dev/null && echo WROTE_CFG; ",
                "mv '{mr}' '{ws}/repos/main.old' 2>/dev/null && echo MV_MAIN; ",
                "mv '{ws}/repos' '{ws}/repos.old' 2>/dev/null && echo MV_REPOS; ",
                "true"
            ),
            mr = main_repo.display(),
            mg = main_git.display(),
            ws = wt_ws.display(),
        ),
    );
    assert_eq!(stdout(&out), "OK\n");
    assert_eq!(
        std::fs::read_to_string(main_repo.join("src.txt")).unwrap(),
        "ok\n"
    );
    assert!(!main_git.join("hooks/pre-commit").exists());
    assert_eq!(
        std::fs::read_to_string(main_git.join("config")).unwrap(),
        "[core]\n"
    );
    assert!(!wt_ws.join("repos/main.old").exists());
    assert!(!wt_ws.join("repos.old").exists());

    // 3. Write root == run folder without `.git`: creating `.git` stays blocked.
    let no_git_run = fx.root.join("no-git-run");
    std::fs::create_dir_all(&no_git_run).unwrap();
    let no_git_policy = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: no_git_run.clone(),
            scratch: fx.scratch.clone(),
            home: fx.home.clone(),
            state_root: fx.state.clone(),
        },
    )
    .write_roots(vec![no_git_run.clone()])
    .build()
    .unwrap();
    let out = run_full_with_policy(
        &sb,
        &no_git_policy,
        "echo ok > ok.txt && echo OK; \
         mkdir -p .git/hooks 2>/dev/null; echo pwn > .git/hooks/pre-commit 2>/dev/null; true",
    );
    assert_eq!(stdout(&out), "OK\n");
    assert_eq!(
        std::fs::read_to_string(no_git_run.join("ok.txt")).unwrap(),
        "ok\n"
    );
    assert!(!no_git_run.join(".git/hooks/pre-commit").exists());

    // 4. Write root is a subdirectory inside the run folder: only that subdir is writable,
    //    while the rest of the run folder and `.git` stay read-only.
    let sub = fx.run.join("allowed");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(fx.run.join("keep.txt"), "original\n").unwrap();
    let sub_policy = fx
        .policy_builder()
        .write_roots(vec![sub.clone()])
        .build()
        .unwrap();
    let out = run_full_with_policy(
        &sb,
        &sub_policy,
        "cat keep.txt && echo ok > allowed/ok.txt && echo SUB_OK; \
         echo bad > outside-sub.txt 2>/dev/null; \
         echo bad > keep.txt 2>/dev/null; \
         echo bad > .git/hooks/pre-commit 2>/dev/null; \
         ln keep.txt allowed/hl-run 2>/dev/null; \
         ln .git/HEAD allowed/hl-git 2>/dev/null; \
         mv allowed/ok.txt escaped.txt 2>/dev/null; true",
    );
    assert_eq!(stdout(&out), "original\nSUB_OK\n");
    assert_eq!(std::fs::read_to_string(sub.join("ok.txt")).unwrap(), "ok\n");
    assert!(!fx.run.join("outside-sub.txt").exists());
    assert!(!fx.run.join("escaped.txt").exists());
    assert_eq!(
        std::fs::read_to_string(fx.run.join("keep.txt")).unwrap(),
        "original\n"
    );
    assert!(!fx.run.join(".git/hooks/pre-commit").exists());
    assert!(!sub.join("hl-run").exists());
    assert!(!sub.join("hl-git").exists());
}

/// Missing, relative, non-directory, empty, or too-broad write roots are refused identically to
/// macOS, and a write root that disappears or becomes a symlink after policy build fails closed.
#[test]
fn relative_missing_or_too_broad_write_roots_are_refused() {
    let fx = Fx::new();
    let env_dir = fx.outside.join(".env.d/out");
    std::fs::create_dir_all(&env_dir).unwrap();
    for (roots, want) in [
        (
            vec![PathBuf::from("relative/out")],
            PolicyError::NotAbsolute,
        ),
        (vec![fx.outside.join("not-there")], PolicyError::PathMissing),
        (
            vec![fx.outside.join("target.txt")],
            PolicyError::NotADirectory,
        ),
        (vec![PathBuf::from("/")], PolicyError::RootTooBroad),
        (vec![fx.home.clone()], PolicyError::RootTooBroad),
        (vec![fx.state.clone()], PolicyError::RootTooBroad),
        (vec![fx.home.join(".ssh")], PolicyError::RootInDenied),
        (vec![env_dir], PolicyError::RootInDenied),
        (Vec::new(), PolicyError::PathMissing),
    ] {
        let got = fx
            .policy_builder()
            .write_roots(roots.clone())
            .build()
            .unwrap_err();
        assert_eq!(got, want, "{roots:?}");
    }
    // Shared Linux socket directories themselves are refused; folders below them stay allowed.
    for shared in ["/tmp", "/run", "/dev/shm", "/var/run"] {
        let p = PathBuf::from(shared);
        if p.is_dir() {
            assert_eq!(
                fx.policy_builder()
                    .write_roots(vec![p.clone()])
                    .build()
                    .unwrap_err(),
                PolicyError::RootTooBroad,
                "{shared} must be refused as a write root"
            );
        }
    }

    let Some(sb) = full_sandbox(&fx) else {
        return;
    };

    // Nested write roots merge to the outermost; swapping `w1/x` to a symlink in command 1 and
    // rebuilding the policy from the recorded write roots for command 2 cannot widen writes.
    let w1 = fx.outside.join("nested-w1");
    let inner = w1.join("x/y");
    let secret = fx.outside.join("nested-secret");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::create_dir_all(secret.join("y")).unwrap();
    std::fs::write(secret.join("y/keep.txt"), "orig").unwrap();
    let nested_policy = fx
        .policy_builder()
        .write_roots(vec![inner, w1.clone()])
        .build()
        .unwrap();
    assert_eq!(nested_policy.write_roots(), Some(&[w1.clone()][..]));
    let out1 = run_full_with_policy(
        &sb,
        &nested_policy,
        &format!(
            "echo ok > '{w}/ok.txt' && rm -rf '{w}/x' && ln -s '{s}' '{w}/x'",
            w = w1.display(),
            s = secret.display()
        ),
    );
    assert!(out1.status.success());
    let nested_policy_2 = fx
        .policy_builder()
        .write_roots(nested_policy.write_roots().unwrap().to_vec())
        .build()
        .unwrap();
    let out2 = run_full_with_policy(
        &sb,
        &nested_policy_2,
        &format!(
            "echo pwn > '{w}/x/y/keep.txt' 2>/dev/null && echo WROTE; true",
            w = w1.display()
        ),
    );
    assert!(!stdout(&out2).contains("WROTE"));
    assert_eq!(std::fs::read_to_string(w1.join("ok.txt")).unwrap(), "ok\n");
    assert_eq!(
        std::fs::read_to_string(secret.join("y/keep.txt")).unwrap(),
        "orig"
    );

    // A write root holding the sandbox probe binary is unconditionally refused with its own code.
    let probe_dir = fx.outside.join("probe-bin");
    std::fs::create_dir_all(&probe_dir).unwrap();
    let probe_copy = probe_dir.join("probe");
    std::fs::copy(PROBE, &probe_copy).unwrap();
    std::fs::set_permissions(&probe_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&probe_copy, std::fs::Permissions::from_mode(0o700)).unwrap();
    let probe_sb = Sandbox::start_with(
        Arc::new(LinuxBwrap::full()),
        &SandboxConfig {
            probe: probe_copy,
            state_root: fx.state.clone(),
            home: fx.home.clone(),
        },
    )
    .expect("sandbox with probe copy");
    let probe_policy = fx
        .policy_builder()
        .write_roots(vec![probe_dir])
        .build()
        .expect("probe_policy");
    assert_eq!(
        probe_sb
            .command(
                &probe_policy,
                Path::new("/bin/true"),
                std::iter::empty::<&str>()
            )
            .unwrap_err(),
        Unavailable::ProbeInWriteRoot
    );

    // A write root removed after `Policy::build` must fail closed, never widen writes.
    let vanished = fx.outside.join("vanished");
    std::fs::create_dir_all(&vanished).unwrap();
    let policy = fx
        .policy_builder()
        .write_roots(vec![vanished.clone()])
        .build()
        .unwrap();
    std::fs::remove_dir(&vanished).unwrap();
    let marker = fx.run.join("ran-after-vanished");
    let spawned = sb
        .command(
            &policy,
            Path::new("/bin/sh"),
            ["-c", &format!("echo x > '{}'", marker.display())],
        )
        .and_then(|mut cmd| {
            cmd.current_dir(&fx.run);
            cmd.spawn()
        });
    assert!(spawned.is_err(), "vanished write root must fail closed");
    assert!(!marker.exists());

    // A write root (or an intermediate ancestor of one) replaced by a symlink after `Policy::build`
    // must be refused before bwrap runs.
    let swapped = fx.outside.join("swapped");
    std::fs::create_dir_all(&swapped).unwrap();
    let policy = fx
        .policy_builder()
        .write_roots(vec![swapped.clone()])
        .build()
        .unwrap();
    std::fs::remove_dir(&swapped).unwrap();
    std::os::unix::fs::symlink(&fx.outside, &swapped).unwrap();
    let err = sb
        .command(&policy, Path::new("/bin/true"), std::iter::empty::<&str>())
        .unwrap_err();
    assert_eq!(err, Unavailable::PolicyNotExpressible);

    let anc_parent = fx.outside.join("anc-parent");
    let anc_leaf = anc_parent.join("leaf");
    let anc_decoy = fx.outside.join("anc-decoy");
    std::fs::create_dir_all(&anc_leaf).unwrap();
    std::fs::create_dir_all(anc_decoy.join("leaf")).unwrap();
    let anc_policy = fx
        .policy_builder()
        .write_roots(vec![anc_leaf])
        .build()
        .unwrap();
    std::fs::remove_dir_all(&anc_parent).unwrap();
    std::os::unix::fs::symlink(&anc_decoy, &anc_parent).unwrap();
    let err = sb
        .command(
            &anc_policy,
            Path::new("/bin/true"),
            std::iter::empty::<&str>(),
        )
        .unwrap_err();
    assert_eq!(err, Unavailable::PolicyNotExpressible);
}

/// Only the bwrap (full) level advertises write roots; the Landlock-only (reduced) level keeps
/// refusing them rather than dropping them silently.
#[test]
fn reduced_level_refuses_write_roots_rather_than_dropping_them() {
    assert!(LinuxBwrap::full().write_roots());
    assert!(!LinuxBwrap::reduced().write_roots());
}

/// Developing Tamma from its own checkout: when the run folder itself holds the running probe
/// binary (no write roots), the turn still runs while the binary stays read-only and its parent
/// folders are pinned.
#[test]
fn run_folder_holding_probe_keeps_probe_read_only_and_pins_parents() {
    let fx = Fx::new();
    if full_sandbox(&fx).is_none() {
        return;
    }
    let probe_dir = fx.run.join("target/debug");
    std::fs::create_dir_all(&probe_dir).unwrap();
    let probe_copy = probe_dir.join("probe");
    std::fs::copy(PROBE, &probe_copy).unwrap();
    std::fs::set_permissions(&probe_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&probe_copy, std::fs::Permissions::from_mode(0o700)).unwrap();
    let orig_len = std::fs::metadata(&probe_copy).unwrap().len();

    let sb = Sandbox::start_with(
        Arc::new(LinuxBwrap::full()),
        &SandboxConfig {
            probe: probe_copy.clone(),
            state_root: fx.state.clone(),
            home: fx.home.clone(),
        },
    )
    .expect("sandbox with probe inside run_root");

    let plain = fx.policy();
    let out = run_full_with_policy(
        &sb,
        &plain,
        concat!(
            "echo ok > new.txt && echo f > target/debug/other.txt ",
            "&& mv target/debug/other.txt target/debug/other-2.txt && rm target/debug/other-2.txt ",
            "&& echo OK; ",
            "echo pwn > target/debug/probe 2>/dev/null && echo WROTE_PROBE; ",
            "rm target/debug/probe 2>/dev/null && echo RM_PROBE; ",
            "mv target/debug/probe target/debug/probe.old 2>/dev/null && echo MV_PROBE; ",
            "mv target/debug target/debug.old 2>/dev/null && echo MV_DEBUG; ",
            "mv target target.old 2>/dev/null && echo MV_TARGET; ",
            "true"
        ),
    );
    assert_eq!(stdout(&out), "OK\n");
    assert_eq!(std::fs::metadata(&probe_copy).unwrap().len(), orig_len);
    assert!(probe_dir.is_dir());
    assert!(!fx.run.join("target/debug.old").exists());
    assert!(!fx.run.join("target.old").exists());
}

#[test]
fn read_only_run_root_blocks_project_writes_with_and_without_git() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else {
        return;
    };
    std::fs::write(fx.run.join("keep.txt"), "original\n").unwrap();
    let ro_policy = || {
        Policy::builder(
            Purpose::AgentCommand,
            RunPaths {
                run_root: fx.run.clone(),
                scratch: fx.scratch.clone(),
                home: fx.home.clone(),
                state_root: fx.state.clone(),
            },
        )
        .read_only_run_root()
        .build()
        .unwrap()
    };

    for has_git in [true, false] {
        if !has_git && fx.run.join(".git").exists() {
            std::fs::remove_dir_all(fx.run.join(".git")).unwrap();
        }
        let policy = ro_policy();
        let mut cmd = sb
            .command(
                &policy,
                Path::new("/bin/sh"),
                [
                    "-c",
                    &format!(
                        "cat keep.txt; \
                         echo bad > created.txt 2>/dev/null && echo WROTE_RUN; \
                         echo bad >> keep.txt 2>/dev/null && echo APPENDED_RUN; \
                         echo ok > {}/ok.txt && echo SCRATCH_OK",
                        fx.scratch.display()
                    ),
                ],
            )
            .expect("read-only command");
        cmd.current_dir(&fx.run).stderr(Stdio::piped());
        let out = cmd.spawn().unwrap().wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "has_git={has_git} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = stdout(&out);
        assert!(text.contains("original"), "has_git={has_git} text={text}");
        assert!(text.contains("SCRATCH_OK"), "has_git={has_git} text={text}");
        assert!(!text.contains("WROTE_RUN"), "has_git={has_git} text={text}");
        assert!(
            !text.contains("APPENDED_RUN"),
            "has_git={has_git} text={text}"
        );
        assert!(!fx.run.join("created.txt").exists());
        assert_eq!(
            std::fs::read_to_string(fx.run.join("keep.txt")).unwrap(),
            "original\n"
        );
        assert_eq!(
            std::fs::read_to_string(fx.scratch.join("ok.txt")).unwrap(),
            "ok\n"
        );
    }
}

const MOUNT_NAMES: [&str; 4] = [".git", ".claude", ".mcp.json", ".tamma"];

fn assert_no_mount_points_remain(dir: &Path) {
    for name in MOUNT_NAMES {
        assert!(
            std::fs::symlink_metadata(dir.join(name)).is_err(),
            "leftover mount point {name} in {}",
            dir.display()
        );
    }
}

#[test]
fn fresh_non_git_folder_blocks_protected_names_and_leaves_no_mount_points() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let fresh = fx.root.join("fresh-non-git");
    std::fs::create_dir(&fresh).unwrap();
    let policy = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: fresh.clone(),
            scratch: fx.scratch.clone(),
            home: fx.home.clone(),
            state_root: fx.state.clone(),
        },
    )
    .build()
    .unwrap();
    let out = run_full_with_policy(
        &sb,
        &policy,
        concat!(
            "echo ok > ok.txt; ",
            "mkdir -p .git/hooks 2>/dev/null && echo WROTE_GIT; ",
            "mkdir -p .claude && echo x > .claude/settings.json 2>/dev/null && echo WROTE_CLAUDE; ",
            "echo x > .mcp.json 2>/dev/null && echo WROTE_MCP; ",
            "mkdir -p .tamma && echo x > .tamma/x 2>/dev/null && echo WROTE_TAMMA; ",
            "echo DONE"
        ),
    );
    assert_eq!(stdout(&out), "DONE\n");
    assert_eq!(
        std::fs::read_to_string(fresh.join("ok.txt")).unwrap(),
        "ok\n"
    );
    assert_no_mount_points_remain(&fresh);
}

#[test]
fn concurrent_commands_keep_protection_and_last_one_cleans_up() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let fresh = fx.root.join("fresh-concurrent");
    std::fs::create_dir(&fresh).unwrap();
    let policy = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: fresh.clone(),
            scratch: fx.scratch.clone(),
            home: fx.home.clone(),
            state_root: fx.state.clone(),
        },
    )
    .build()
    .unwrap();
    let a_ready = fx.scratch.join("a_ready");
    let b_done = fx.scratch.join("b_done");
    let script_a = format!(
        "touch {ready}; \
         i=0; while [ ! -f {go} ] && [ $i -lt 500 ]; do sleep 0.02; i=$((i+1)); done; \
         mkdir -p .claude/x 2>/dev/null && echo WROTE_CLAUDE_DIR; \
         echo x > .claude/settings.json 2>/dev/null && echo WROTE_CLAUDE_FILE; \
         echo x > .mcp.json 2>/dev/null && echo WROTE_MCP; \
         echo x > .tamma/x 2>/dev/null && echo WROTE_TAMMA; \
         echo x > .git/x 2>/dev/null && echo WROTE_GIT; \
         echo A_DONE",
        ready = a_ready.display(),
        go = b_done.display(),
    );
    let mut cmd_a = sb
        .command(&policy, Path::new("/bin/sh"), ["-c", &script_a])
        .unwrap();
    cmd_a.current_dir(&fresh).stderr(Stdio::piped());
    let child_a = cmd_a.spawn().expect("spawn A");

    let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !a_ready.exists() {
        assert!(
            std::time::Instant::now() < wait_deadline,
            "timed out waiting for command A to start"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // Run short command B while A is live: B finishes first and must NOT remove A's mount points.
    let out_b = run_full_with_policy(&sb, &policy, "echo B_DONE");
    assert_eq!(stdout(&out_b), "B_DONE\n");

    // Let A attempt writes after B has exited.
    std::fs::write(&b_done, "go\n").unwrap();
    let out_a = child_a.wait_with_output().unwrap();
    assert!(
        out_a.status.success(),
        "{}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert_eq!(stdout(&out_a), "A_DONE\n");
    assert_no_mount_points_remain(&fresh);
}

#[test]
fn background_child_after_shell_exit_leaves_no_mount_points() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let fresh = fx.root.join("fresh-bg");
    std::fs::create_dir(&fresh).unwrap();
    let policy = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: fresh.clone(),
            scratch: fx.scratch.clone(),
            home: fx.home.clone(),
            state_root: fx.state.clone(),
        },
    )
    .build()
    .unwrap();
    let out = run_full_with_policy(
        &sb,
        &policy,
        "(sleep 0.2; mkdir -p .claude/x 2>/dev/null; echo x > .mcp.json 2>/dev/null) & echo EXITED",
    );
    assert_eq!(stdout(&out), "EXITED\n");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_no_mount_points_remain(&fresh);
}

#[test]
fn ancestor_write_root_holding_run_folder_leaves_no_mount_points() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let ws = fx.root.join("fresh-ws");
    let proj = ws.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let policy = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: proj.clone(),
            scratch: fx.scratch.clone(),
            home: fx.home.clone(),
            state_root: fx.state.clone(),
        },
    )
    .write_roots(vec![ws.clone()])
    .build()
    .unwrap();
    let out = run_full_with_policy(
        &sb,
        &policy,
        &format!(
            "echo ok > ok.txt && echo ok > {ws}/ok.txt; \
             echo x > .claude/settings.json 2>/dev/null && echo WROTE_PROJ_CLAUDE; \
             echo x > .mcp.json 2>/dev/null && echo WROTE_PROJ_MCP; \
             echo x > {ws}/.claude/settings.json 2>/dev/null && echo WROTE_WS_CLAUDE; \
             echo x > {ws}/.mcp.json 2>/dev/null && echo WROTE_WS_MCP; \
             echo DONE",
            ws = ws.display()
        ),
    );
    assert_eq!(stdout(&out), "DONE\n");
    assert_eq!(
        std::fs::read_to_string(proj.join("ok.txt")).unwrap(),
        "ok\n"
    );
    assert_eq!(std::fs::read_to_string(ws.join("ok.txt")).unwrap(), "ok\n");
    assert_no_mount_points_remain(&proj);
    assert_no_mount_points_remain(&ws);
}

#[test]
fn concurrent_project_check_and_agent_command_share_mount_lock() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let fresh = fx.root.join("fresh-check-and-agent");
    std::fs::create_dir(&fresh).unwrap();
    let paths = RunPaths {
        run_root: fresh.clone(),
        scratch: fx.scratch.clone(),
        home: fx.home.clone(),
        state_root: fx.state.clone(),
    };
    // `CommandSandbox::check_policy` builds an `AgentCommand` policy and `LocalRunner::run_confined`
    // takes ownership via `into_parts()`.
    let check_policy = Policy::builder(Purpose::AgentCommand, paths.clone())
        .build()
        .unwrap();
    let agent_policy = Policy::builder(Purpose::AgentCommand, paths)
        .build()
        .unwrap();
    let check_ready = fx.scratch.join("check_ready");
    let agent_done = fx.scratch.join("agent_done");
    let check_script = format!(
        "touch {ready}; \
         i=0; while [ ! -f {go} ] && [ $i -lt 500 ]; do sleep 0.02; i=$((i+1)); done; \
         mkdir -p .claude/x 2>/dev/null && echo WROTE_CLAUDE; \
         echo x > .mcp.json 2>/dev/null && echo WROTE_MCP; \
         echo CHECK_DONE",
        ready = check_ready.display(),
        go = agent_done.display(),
    );
    let mut check_cmd = sb
        .command(&check_policy, Path::new("/bin/sh"), ["-c", &check_script])
        .unwrap();
    check_cmd.current_dir(&fresh).stderr(Stdio::piped());
    // Exercise `into_parts()` exactly as `LocalRunner::run_confined` does, holding the lease
    // until after the child is waited on.
    let (mut check_child, mut check_stdout, _receipt, check_lease) =
        check_cmd.spawn().expect("spawn project check").into_parts();

    let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !check_ready.exists() {
        assert!(
            std::time::Instant::now() < wait_deadline,
            "timed out waiting for project check to start"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let agent_out = run_full_with_policy(&sb, &agent_policy, "echo AGENT_DONE");
    assert_eq!(stdout(&agent_out), "AGENT_DONE\n");

    std::fs::write(&agent_done, "go\n").unwrap();
    let mut check_out_text = String::new();
    std::io::Read::read_to_string(&mut check_stdout, &mut check_out_text).unwrap();
    let status = check_child.wait().unwrap();
    drop(check_lease);
    assert!(status.success());
    assert_eq!(check_out_text, "CHECK_DONE\n");
    assert_no_mount_points_remain(&fresh);
}

#[test]
fn protected_checkout_symlinks_in_writable_dir_are_refused_naming_the_link() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    for (name, make_dir) in [(".claude", true), (".mcp.json", false), (".tamma", true)] {
        let outside_target = fx.outside.join(format!("ext-{name}"));
        let inside_target = fx.run.join(format!("int-{name}"));
        if make_dir {
            std::fs::create_dir_all(&outside_target).unwrap();
            std::fs::create_dir_all(&inside_target).unwrap();
        } else {
            std::fs::write(&outside_target, "{}\n").unwrap();
            std::fs::write(&inside_target, "{}\n").unwrap();
        }
        let link = fx.run.join(name);
        for target in [&outside_target, &inside_target] {
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).unwrap();
            let err = sb
                .command(&fx.policy(), Path::new("/bin/true"), Vec::<String>::new())
                .unwrap_err();
            assert_eq!(
                err,
                Unavailable::ProtectedSymlink(name),
                "expected ProtectedSymlink({name}) for target {}",
                target.display()
            );
            assert_eq!(err.protected_symlink_name(), Some(name));
        }
        std::fs::remove_file(&link).unwrap();
    }
}

#[test]
fn protected_checkout_symlink_in_read_only_run_root_allows_command_and_denies_writable_target() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let out_root = fx.root.join("disjoint-out");
    let writable_claude_target = out_root.join("linked-claude");
    std::fs::create_dir_all(&writable_claude_target).unwrap();
    std::fs::write(writable_claude_target.join("settings.json"), "{}\n").unwrap();
    let outside_mcp = fx.outside.join("shared-mcp.json");
    std::fs::write(&outside_mcp, "{}\n").unwrap();

    std::os::unix::fs::symlink(&writable_claude_target, fx.run.join(".claude")).unwrap();
    std::os::unix::fs::symlink(&outside_mcp, fx.run.join(".mcp.json")).unwrap();

    // `run_root` is read-only because `write_roots` is disjoint (`out_root`).
    // The symlinks in `run_root` cannot be unlinked/replaced, AND `.claude`'s target inside
    // `out_root` must also stay read-only.
    let policy = fx
        .policy_builder()
        .write_roots(vec![out_root.clone()])
        .build()
        .unwrap();
    let out = run_full_with_policy(
        &sb,
        &policy,
        &format!(
            "echo ok > {out}/ok.txt; \
             rm -f .claude 2>/dev/null && echo RM_CLAUDE; \
             rm -f .mcp.json 2>/dev/null && echo RM_MCP; \
             echo evil > {target}/settings.json 2>/dev/null && echo WROTE_TARGET; \
             echo DONE",
            out = out_root.display(),
            target = writable_claude_target.display(),
        ),
    );
    assert_eq!(stdout(&out), "DONE\n");
    assert_eq!(
        std::fs::read_to_string(out_root.join("ok.txt")).unwrap(),
        "ok\n"
    );
    assert_eq!(
        std::fs::read_to_string(writable_claude_target.join("settings.json")).unwrap(),
        "{}\n"
    );
    assert!(fx
        .run
        .join(".claude")
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(fx
        .run
        .join(".mcp.json")
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_symlink());
}

#[test]
fn settings_symlink_inside_real_claude_dir_denies_writable_target() {
    let fx = Fx::new();
    let Some(sb) = full_sandbox(&fx) else { return };
    let target = fx.run.join("shared-settings.json");
    std::fs::write(&target, "{\"ok\":true}\n").unwrap();
    std::fs::create_dir_all(fx.run.join(".claude")).unwrap();
    std::os::unix::fs::symlink(&target, fx.run.join(".claude/settings.json")).unwrap();

    let out = run_full(
        &sb,
        &fx,
        "echo ok > work.txt; \
         echo evil > shared-settings.json 2>/dev/null && echo WROTE_TARGET; \
         rm -f .claude/settings.json 2>/dev/null && echo RM_LINK; \
         echo DONE",
    );
    assert_eq!(stdout(&out), "DONE\n");
    assert_eq!(
        std::fs::read_to_string(fx.run.join("work.txt")).unwrap(),
        "ok\n"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"ok\":true}\n");
}
