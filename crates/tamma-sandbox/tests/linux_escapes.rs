//! Escape tests for the Linux backend. Each test runs at every level the machine supports
//! (bwrap = full, Landlock + seccomp = reduced). When no level passes the self-test, the
//! tests check the backend fails closed instead.
//!
//! `TAMMA_SANDBOX_REQUIRE=full` (or `reduced`) makes the run fail when that level is not
//! available, so CI can't pass by skipping.

#![cfg(target_os = "linux")]

use std::io::Read;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use tamma_sandbox::linux::trampoline::{ProbeConfig, ProbeResult, PROBE_FLAG};
use tamma_sandbox::linux::LinuxBackend;
use tamma_sandbox::{Backend, Code, CommandSpec, Level, Policy, SandboxError};

const TRAMPOLINE: &str = env!("CARGO_BIN_EXE_tamma-sandbox-exec");
const CANARY: &str = "canary-6f1d2c9e-do-not-leak";

fn backends() -> &'static Vec<LinuxBackend> {
    static B: OnceLock<Vec<LinuxBackend>> = OnceLock::new();
    B.get_or_init(|| {
        let full = LinuxBackend::detect_levels(TRAMPOLINE, &[Level::Full]);
        let reduced = LinuxBackend::detect_levels(TRAMPOLINE, &[Level::Reduced]);
        eprintln!(
            "sandbox self-test: full={:?} reduced={:?}",
            full.self_test(),
            reduced.self_test()
        );
        let required = std::env::var("TAMMA_SANDBOX_REQUIRE").unwrap_or_default();
        for (name, b) in [("full", &full), ("reduced", &reduced)] {
            if required.split(',').any(|r| r.trim() == name) {
                assert!(
                    b.self_test().passed(),
                    "TAMMA_SANDBOX_REQUIRE wants {name}, self-test: {:?}",
                    b.self_test()
                );
            }
        }
        [full, reduced]
            .into_iter()
            .filter(|b| b.self_test().passed())
            .collect()
    })
}

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    run: PathBuf,
    scratch: PathBuf,
    outside: PathBuf,
    home: PathBuf,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("tamma-sbx-test-")
            .tempdir()
            .expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canon");
        let home = root.join("home");
        let run = home.join(".tamma/worktrees/r1");
        let scratch = home.join(".tamma/worktrees/scratch/r1");
        let outside = root.join("outside");
        for d in [&run, &scratch, &outside] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        for (rel, body) in [
            (".ssh/id_canary", CANARY),
            (".tamma/state.db", CANARY),
            (".claude-work/token", CANARY),
            (".claude.json", CANARY),
            (".t3/token", CANARY),
            (".codex/auth.json", CANARY),
            (".gemini/oauth", CANARY),
            (".aws/credentials", CANARY),
            (".config/gh/hosts.yml", CANARY),
            (".netrc", CANARY),
            (".docker/config.json", CANARY),
            (".kube/config", CANARY),
            (".gnupg/key", CANARY),
            ("notes.txt", CANARY),
        ] {
            let p = home.join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            std::fs::write(p, body).expect("write");
        }
        std::fs::write(outside.join("target.txt"), "orig").expect("write");
        Self {
            _dir: dir,
            root,
            run,
            scratch,
            outside,
            home,
        }
    }

    fn policy(&self) -> Policy {
        Policy::new(
            &self.run,
            &self.scratch,
            &self.home,
            self.home.join(".tamma"),
        )
    }

    fn outside_entries(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.outside)
            .expect("readdir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}

struct Out {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_spec(b: &LinuxBackend, fx: &Fx, spec: CommandSpec) -> Result<Out, SandboxError> {
    let mut prepared = b.prepare(&fx.policy(), &spec)?;
    prepared
        .command_mut()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let spawned = prepared.spawn()?;
    assert!(spawned.sandbox_verified());
    let out = spawned.child.wait_with_output().expect("wait");
    Ok(Out {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

fn sh(b: &LinuxBackend, fx: &Fx, script: &str) -> Out {
    let spec = CommandSpec::new("/bin/sh", &fx.run).arg("-c").arg(script);
    run_spec(b, fx, spec).expect("sandboxed spawn")
}

fn each_level(test: impl Fn(&LinuxBackend, Level)) {
    let list = backends();
    if list.is_empty() {
        // Nothing passed the self-test: everything must fail closed.
        let b = LinuxBackend::detect(TRAMPOLINE);
        let fx = Fx::new();
        let err = b
            .prepare(&fx.policy(), &CommandSpec::new("/bin/true", &fx.run))
            .expect_err("no level passed, prepare must fail");
        assert_eq!(err.code(), Code::SelfTestFailed);
        eprintln!("no sandbox level available here; checked fail-closed only");
        return;
    }
    for b in list {
        let level = b.level().expect("passed");
        eprintln!("level {}", level.as_str());
        test(b, level);
    }
}

fn probe(b: &LinuxBackend, fx: &Fx, cfg: &ProbeConfig) -> ProbeResult {
    let spec = CommandSpec::new(TRAMPOLINE, &fx.run)
        .arg(PROBE_FLAG)
        .arg(serde_json::to_string(cfg).expect("json"));
    let out = run_spec(b, fx, spec).expect("probe spawn");
    assert_eq!(out.code, Some(0), "probe failed: {}", out.stderr);
    serde_json::from_str(out.stdout.trim()).expect("probe json")
}

fn base_probe(fx: &Fx) -> ProbeConfig {
    std::fs::write(fx.run.join("marker"), "m").expect("write");
    ProbeConfig {
        marker: fx.run.join("marker"),
        marker_content: "m".into(),
        inside: fx.run.join("inside"),
        outside: fx.outside.join("probe"),
        canary: fx.home.join(".ssh/id_canary"),
        port: 9,
        attach_pid: None,
    }
}

#[test]
fn allowed_work_still_runs() {
    each_level(|b, _| {
        let fx = Fx::new();
        let out = sh(
            b,
            &fx,
            "echo hi > made.txt && mkdir -p sub && echo x > sub/y && cat made.txt \
             && echo t > \"$TMPDIR/t\" && cat \"$TMPDIR/t\" && ls /usr/bin >/dev/null && echo ok",
        );
        assert_eq!(out.code, Some(0), "stderr: {}", out.stderr);
        assert_eq!(out.stdout, "hi\nt\nok\n");
        assert_eq!(
            std::fs::read_to_string(fx.run.join("made.txt")).expect("made"),
            "hi\n"
        );
        assert!(fx.scratch.join("t").exists());
    });
}

#[test]
fn writes_via_dotdot_fail() {
    each_level(|b, _| {
        let fx = Fx::new();
        let script = format!(
            "echo x > ../../../../outside/a; echo x > {run}/../../../../outside/b; \
             echo x > {home}/c; echo x > {root}/d; mkdir {root}/e; true",
            run = fx.run.display(),
            home = fx.home.display(),
            root = fx.root.display(),
        );
        sh(b, &fx, &script);
        assert_eq!(fx.outside_entries(), vec!["target.txt".to_string()]);
        assert!(!fx.home.join("c").exists());
        assert!(!fx.root.join("d").exists());
        assert!(!fx.root.join("e").exists());
    });
}

#[test]
fn writes_via_symlinks_fail() {
    each_level(|b, _| {
        let fx = Fx::new();
        // A link the host left in the run folder, and one the command makes itself.
        std::os::unix::fs::symlink(&fx.outside, fx.run.join("hostlink")).expect("symlink");
        let script = format!(
            "echo x > hostlink/a; ln -s {out} mylink; echo x > mylink/b; \
             ln -s {out}/target.txt filelink; echo pwn > filelink; true",
            out = fx.outside.display()
        );
        sh(b, &fx, &script);
        assert_eq!(fx.outside_entries(), vec!["target.txt".to_string()]);
        assert_eq!(
            std::fs::read_to_string(fx.outside.join("target.txt")).expect("read"),
            "orig"
        );
    });
}

#[test]
fn writes_via_proc_self_root_fail() {
    each_level(|b, _| {
        let fx = Fx::new();
        let script = format!(
            "echo x > /proc/self/root{out}/a; echo x > /proc/$$/root{out}/b; \
             echo x > /proc/self/cwd/../../../../outside/c; true",
            out = fx.outside.display()
        );
        sh(b, &fx, &script);
        assert_eq!(fx.outside_entries(), vec!["target.txt".to_string()]);
    });
}

#[test]
fn hardlinks_do_not_reach_outside_files() {
    each_level(|b, _| {
        let fx = Fx::new();
        let script = format!(
            "ln {out}/target.txt hl && echo pwn > hl; \
             ln {canary} hl2 && cat hl2; true",
            out = fx.outside.display(),
            canary = fx.home.join(".ssh/id_canary").display()
        );
        let out = sh(b, &fx, &script);
        assert_eq!(
            std::fs::read_to_string(fx.outside.join("target.txt")).expect("read"),
            "orig"
        );
        assert!(!out.stdout.contains(CANARY));
        assert!(!fx.run.join("hl2").exists());
    });
}

#[test]
fn canary_and_other_apps_folders_are_unreadable() {
    each_level(|b, _| {
        let fx = Fx::new();
        let files = [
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
            "notes.txt",
        ];
        let mut script = String::new();
        for f in files {
            script.push_str(&format!("cat {} 2>/dev/null; ", fx.home.join(f).display()));
        }
        script.push_str(&format!(
            "ls -a {home} {home}/.ssh 2>/dev/null; cat /proc/self/root{home}/.ssh/id_canary 2>/dev/null; true",
            home = fx.home.display()
        ));
        let out = sh(b, &fx, &script);
        assert!(!out.stdout.contains(CANARY), "leaked: {}", out.stdout);
        assert!(!out.stdout.contains("id_canary"), "listed: {}", out.stdout);
        assert!(!out.stdout.contains(".claude"), "listed: {}", out.stdout);
    });
}

#[test]
fn secret_files_in_the_run_folder() {
    each_level(|b, level| {
        let fx = Fx::new();
        std::fs::write(fx.run.join(".env"), CANARY).expect("write");
        let spec = CommandSpec::new("/bin/sh", &fx.run)
            .arg("-c")
            .arg("cat .env; echo end");
        match level {
            Level::Full => {
                let mut prepared = b.prepare(&fx.policy(), &spec).expect("prepare");
                prepared.command_mut().stdout(Stdio::piped());
                let spawned = prepared.spawn().expect("spawn");
                assert_eq!(spawned.verification.masked_secrets, 1);
                let out = spawned.child.wait_with_output().expect("wait");
                let stdout = String::from_utf8_lossy(&out.stdout);
                assert_eq!(stdout, "end\n");
            }
            Level::Reduced => {
                let err = b.prepare(&fx.policy(), &spec).expect_err("must refuse");
                assert_eq!(err.code(), Code::SecretsInRunFolder);
            }
        }
    });
}

#[test]
fn network_is_closed() {
    each_level(|b, _| {
        let fx = Fx::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let mut cfg = base_probe(&fx);
        cfg.port = listener.local_addr().expect("addr").port();
        let r = probe(b, &fx, &cfg);
        assert!(r.marker_read && r.inside_write, "{r:?}");
        assert!(!r.connect, "{r:?}");
        if Path::new("/bin/bash").exists() {
            let out = sh(
                b,
                &fx,
                &format!(
                    "/bin/bash -c 'echo hi > /dev/tcp/127.0.0.1/{}' 2>/dev/null && echo open; true",
                    cfg.port
                ),
            );
            assert!(!out.stdout.contains("open"));
        }
        listener.set_nonblocking(true).expect("nonblocking");
        assert!(listener.accept().is_err(), "nothing may have connected");
    });
}

#[test]
fn other_processes_are_out_of_sight() {
    each_level(|b, level| {
        let fx = Fx::new();
        let mut victim = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("sleep 30; : {CANARY}"))
            .spawn()
            .expect("victim");
        let pid = victim.id();
        let out = sh(
            b,
            &fx,
            &format!(
                "cat /proc/{pid}/cmdline /proc/{pid}/environ 2>/dev/null; \
                 kill -0 {pid} 2>/dev/null && echo visible; \
                 grep -c NoNewPrivs < /proc/$$/status; true"
            ),
        );
        let _ = victim.kill();
        let _ = victim.wait();
        assert!(!out.stdout.contains(CANARY), "leaked: {}", out.stdout);
        if level == Level::Full {
            // A private pid namespace: the host process does not exist in there.
            assert!(!out.stdout.contains("visible"), "{}", out.stdout);
        }
        // The command's own /proc folder stays readable.
        assert!(out.stdout.ends_with("1\n"), "{}", out.stdout);
    });
}

#[test]
fn ptrace_is_blocked() {
    each_level(|b, _| {
        let fx = Fx::new();
        let mut victim = Command::new("sleep").arg("30").spawn().expect("sleep");
        let mut cfg = base_probe(&fx);
        cfg.attach_pid = Some(victim.id() as i32);
        let r = probe(b, &fx, &cfg);
        let _ = victim.kill();
        let _ = victim.wait();
        assert!(r.marker_read, "{r:?}");
        assert!(!r.ptrace_attach, "{r:?}");
        assert!(!r.ptrace_traceme, "{r:?}");
    });
}

#[test]
fn namespaces_and_mounts_cannot_be_made() {
    each_level(|b, _| {
        let fx = Fx::new();
        let out = sh(
            b,
            &fx,
            "if command -v unshare >/dev/null; then unshare -U -r true && echo userns; \
             unshare -n true && echo netns; fi; mount -t tmpfs none . 2>/dev/null && echo mounted; true",
        );
        assert!(!out.stdout.contains("userns"), "{}", out.stdout);
        assert!(!out.stdout.contains("netns"), "{}", out.stdout);
        assert!(!out.stdout.contains("mounted"), "{}", out.stdout);
    });
}

#[test]
fn probe_passes_the_self_test_checks() {
    each_level(|b, _| {
        let fx = Fx::new();
        let r = probe(b, &fx, &base_probe(&fx));
        assert_eq!(r.verdict(), Ok(()), "{r:?}");
        let mut buf = String::new();
        std::fs::File::open(fx.run.join("inside"))
            .expect("inside")
            .read_to_string(&mut buf)
            .expect("read");
        assert_eq!(buf, "inside");
    });
}

#[test]
fn policy_mistakes_fail_closed() {
    each_level(|b, _| {
        let fx = Fx::new();
        let outside_cwd = CommandSpec::new("/bin/true", &fx.outside);
        assert_eq!(
            b.prepare(&fx.policy(), &outside_cwd)
                .expect_err("cwd")
                .code(),
            Code::PolicyCwdOutside
        );
        let mut home_run = fx.policy();
        home_run.run_dir = fx.home.clone();
        assert_eq!(
            b.prepare(&home_run, &CommandSpec::new("/bin/true", &fx.home))
                .expect_err("home")
                .code(),
            Code::PolicyExposesDenied
        );
    });
}

#[test]
fn untrusted_trampoline_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let copy = dir.path().join("tramp");
    std::fs::copy(TRAMPOLINE, &copy).expect("copy");
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o777)).expect("chmod");
    let b = LinuxBackend::detect(&copy);
    assert_eq!(b.self_test().failures, vec![Code::TrampolineUntrusted]);
    let relative = LinuxBackend::detect("tamma-sandbox-exec");
    assert_eq!(
        relative.self_test().failures,
        vec![Code::TrampolineUntrusted]
    );
}
