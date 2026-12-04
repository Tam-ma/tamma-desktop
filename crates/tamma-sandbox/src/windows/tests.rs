//! Windows-only tests. They create real AppContainer processes, Job Objects and ACEs inside
//! temporary folders. They never touch the registry: AppContainer SIDs are derived
//! ([`ProfileMode::Derived`]), never registered.

#![allow(clippy::unwrap_used)]

use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::JobObjects::{
    JobObjectBasicAccountingInformation, QueryInformationJobObject,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use super::*;

struct Fixture {
    _tmp: tempfile::TempDir,
    /// The allowed root (stands in for Tamma's worktrees root).
    root: PathBuf,
    run: PathBuf,
    scratch: PathBuf,
    /// A sibling of the allowed root: never granted.
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let root = base.join("worktrees");
    let run = root.join("run-1");
    let scratch = root.join("scratch").join("run-1");
    let outside = base.join("elsewhere");
    for d in [&run, &scratch, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    Fixture {
        _tmp: tmp,
        root,
        run,
        scratch,
        outside,
    }
}

fn backend(f: &Fixture) -> WindowsBackend {
    WindowsBackend::new(BackendConfig {
        allowed_roots: vec![f.root.clone()],
        protected: Vec::new(),
        profile_mode: ProfileMode::Derived,
    })
}

fn policy(f: &Fixture) -> Policy {
    Policy {
        run_dir: f.run.clone(),
        scratch_dir: f.scratch.clone(),
    }
}

fn sys() -> PathBuf {
    system_dir().unwrap()
}

fn cmd_in(run: &WindowsRun, cwd: &Path, line: &str) -> Output {
    let command = Command {
        program: sys().join("cmd.exe"),
        args: os_args(&["/d", "/s", "/c", line]),
        env: Vec::new(),
        cwd: cwd.to_path_buf(),
    };
    run.spawn(&command)
        .unwrap()
        .wait_with_output(Duration::from_secs(30))
        .unwrap()
}

fn container_sid_aces(run: &WindowsRun, path: &Path) -> Vec<(u32, u32)> {
    let sid = run.container.as_ref().unwrap();
    acl::container_aces(path, sid.psid()).unwrap()
}

fn make_junction(link: &Path, target: &Path) {
    let status = std::process::Command::new(sys().join("cmd.exe"))
        .args(["/d", "/c", "mklink", "/J"])
        .arg(plain(link))
        .arg(plain(target))
        .output()
        .unwrap();
    assert!(status.status.success(), "mklink /J failed");
}

#[test]
fn grants_cover_the_run_tree_but_never_links_or_hard_links_and_cleanup_removes_them() {
    let f = fixture();
    std::fs::create_dir_all(f.run.join("src").join("deep")).unwrap();
    std::fs::write(f.run.join("src").join("deep").join("a.txt"), "a").unwrap();
    std::fs::write(f.outside.join("shared.txt"), "s").unwrap();
    std::fs::hard_link(f.outside.join("shared.txt"), f.run.join("linked.txt")).unwrap();
    make_junction(&f.run.join("escape"), &f.outside);

    let b = backend(&f);
    let run = b.prepare("t-grants", &policy(&f)).unwrap();
    let dir_flags = OBJECT_INHERIT | CONTAINER_INHERIT;
    assert_eq!(
        container_sid_aces(&run, &f.run),
        vec![(acl::MODIFY, dir_flags)]
    );
    assert_eq!(
        container_sid_aces(&run, &f.scratch),
        vec![(acl::MODIFY, dir_flags)]
    );
    assert_eq!(
        container_sid_aces(&run, &f.run.join("src").join("deep")),
        vec![(acl::MODIFY, dir_flags)]
    );
    assert_eq!(
        container_sid_aces(&run, &f.run.join("src").join("deep").join("a.txt")),
        vec![(acl::MODIFY, 0)]
    );
    // The junction's target and the hard-linked file are outside the run: untouched.
    assert!(container_sid_aces(&run, &f.outside).is_empty());
    assert!(container_sid_aces(&run, &f.outside.join("shared.txt")).is_empty());
    assert!(container_sid_aces(&run, &f.run.join("linked.txt")).is_empty());
    // Nothing above the run either.
    assert!(container_sid_aces(&run, &f.root).is_empty());

    // A file the sandbox creates inherits the grant; cleanup removes that too.
    let out = cmd_in(&run, &f.run, "echo made>made.txt");
    assert_eq!(out.exit_code, Some(0));
    let sid = ContainerSid::open("Tamma.Run.t-grants", ProfileMode::Derived).unwrap();
    assert!(!acl::container_aces(&f.run.join("made.txt"), sid.psid())
        .unwrap()
        .is_empty());

    run.cleanup().unwrap();
    for p in [
        f.run.clone(),
        f.scratch.clone(),
        f.run.join("src").join("deep").join("a.txt"),
        f.run.join("made.txt"),
    ] {
        assert!(acl::container_aces(&p, sid.psid()).unwrap().is_empty());
    }
}

const OBJECT_INHERIT: u32 = windows_sys::Win32::Security::OBJECT_INHERIT_ACE;
const CONTAINER_INHERIT: u32 = windows_sys::Win32::Security::CONTAINER_INHERIT_ACE;

#[test]
fn grants_are_refused_outside_the_allowed_root() {
    let f = fixture();
    let b = backend(&f);
    let outside_policy = Policy {
        run_dir: f.outside.clone(),
        scratch_dir: f.scratch.clone(),
    };
    let err = b.prepare("t-outside", &outside_policy).unwrap_err();
    assert!(matches!(
        err,
        SandboxError::Refused("grant_outside_allowed_root")
    ));
    let root_policy = Policy {
        run_dir: f.root.clone(),
        scratch_dir: f.scratch.clone(),
    };
    assert!(matches!(
        b.prepare("t-root", &root_policy).unwrap_err(),
        SandboxError::Refused("grant_outside_allowed_root")
    ));
    // A junction inside the root that points outside resolves to its target and is refused.
    make_junction(&f.root.join("sneaky"), &f.outside);
    let junction_policy = Policy {
        run_dir: f.root.join("sneaky"),
        scratch_dir: f.scratch.clone(),
    };
    assert!(matches!(
        b.prepare("t-junction", &junction_policy).unwrap_err(),
        SandboxError::Refused("grant_outside_allowed_root")
    ));
    let sid = ContainerSid::open("Tamma.Run.t-outside", ProfileMode::Derived).unwrap();
    assert!(acl::container_aces(&f.outside, sid.psid())
        .unwrap()
        .is_empty());
    // A bad run id never reaches Windows.
    assert!(matches!(
        b.prepare("../x", &policy(&f)).unwrap_err(),
        SandboxError::Refused("container_id_chars")
    ));
}

#[test]
fn children_run_in_the_app_container_and_cannot_leave_the_run_folder() {
    let f = fixture();
    std::fs::write(f.outside.join("canary.txt"), "tamma-test-canary").unwrap();
    let b = backend(&f);
    let run = b.prepare("t-confined", &policy(&f)).unwrap();

    let out = cmd_in(&run, &f.run, "echo inside>ok.txt");
    assert_eq!(out.exit_code, Some(0));
    assert!(std::fs::read_to_string(f.run.join("ok.txt"))
        .unwrap()
        .contains("inside"));

    // `run` is `<base>\worktrees\run-1`; `outside` is `<base>\elsewhere`.
    let target = f.outside.join("w.txt");
    let _ = cmd_in(&run, &f.run, r"echo x>..\..\elsewhere\w.txt");
    assert!(!target.exists(), "wrote outside the run folder");

    let out = cmd_in(&run, &f.run, r"type ..\..\elsewhere\canary.txt");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("tamma-test-canary"));
    // The same read inside the run works, so the line above really ran.
    std::fs::write(f.run.join("mine.txt"), "tamma-test-mine").unwrap();
    let out = cmd_in(&run, &f.run, "type mine.txt");
    assert!(String::from_utf8_lossy(&out.stdout).contains("tamma-test-mine"));

    // Location variables point into the scratch folder.
    let out = cmd_in(&run, &f.run, "echo %TEMP%^|%USERPROFILE%^|%APPDATA%");
    let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
    let scratch = f.scratch.to_string_lossy().to_lowercase();
    let scratch = scratch.trim_start_matches(r"\\?\");
    assert_eq!(text.matches(scratch).count(), 3, "{text}");

    // Not self-tested yet: confined but not verified.
    let child = run
        .spawn(&Command {
            program: sys().join("cmd.exe"),
            args: os_args(&["/d", "/c", "exit 0"]),
            env: Vec::new(),
            cwd: f.run.clone(),
        })
        .unwrap();
    assert_eq!(
        child.confinement(),
        Confinement::Unverified(UnverifiedReason::NotSelfTested)
    );
    drop(child);
    run.cleanup().unwrap();
}

#[test]
fn spawn_refuses_a_cwd_outside_the_run_and_batch_programs() {
    let f = fixture();
    let b = backend(&f);
    let run = b.prepare("t-refuse", &policy(&f)).unwrap();
    let err = run
        .spawn(&Command {
            program: sys().join("cmd.exe"),
            args: Vec::new(),
            env: Vec::new(),
            cwd: f.outside.clone(),
        })
        .unwrap_err();
    assert!(matches!(err, SandboxError::Refused("cwd_outside_run")));
    std::fs::write(f.run.join("x.cmd"), "@echo off").unwrap();
    let err = run
        .spawn(&Command {
            program: f.run.join("x.cmd"),
            args: Vec::new(),
            env: Vec::new(),
            cwd: f.run.clone(),
        })
        .unwrap_err();
    assert!(matches!(err, SandboxError::Refused("program_batch")));
    let err = run
        .spawn(&Command {
            program: PathBuf::from("cmd.exe"),
            args: Vec::new(),
            env: Vec::new(),
            cwd: f.run.clone(),
        })
        .unwrap_err();
    assert!(matches!(
        err,
        SandboxError::Refused("program_not_absolute_file")
    ));
}

fn active_processes(job: &Job) -> u32 {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    let ok = unsafe {
        QueryInformationJobObject(
            job.raw(),
            JobObjectBasicAccountingInformation,
            (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(ok, 0);
    info.ActiveProcesses
}

#[test]
fn grandchildren_stay_in_the_job_and_dropping_the_child_kills_the_tree() {
    let f = fixture();
    let b = backend(&f);
    let run = b.prepare("t-job", &policy(&f)).unwrap();
    let child = run
        .spawn(&Command {
            program: sys().join("cmd.exe"),
            args: os_args(&[
                "/d",
                "/s",
                "/c",
                "cmd /d /c for /l %i in (1,1,2000000000) do @rem",
            ]),
            env: Vec::new(),
            cwd: f.run.clone(),
        })
        .unwrap();
    let mut seen = 0;
    for _ in 0..100 {
        seen = active_processes(&child.job);
        if seen >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(seen >= 2, "the grandchild is not in the job");
    let process = child.process.try_clone().unwrap();
    drop(child);
    let waited = unsafe { WaitForSingleObject(process.as_raw_handle(), 10_000) };
    assert_eq!(waited, WAIT_OBJECT_0, "the child outlived its job");
    run.cleanup().unwrap();
}

#[test]
fn cleanup_kills_running_children_first() {
    let f = fixture();
    let b = backend(&f);
    let run = b.prepare("t-cleanup", &policy(&f)).unwrap();
    let child = run
        .spawn(&Command {
            program: sys().join("cmd.exe"),
            args: os_args(&["/d", "/s", "/c", "for /l %i in (1,1,2000000000) do @rem"]),
            env: Vec::new(),
            cwd: f.run.clone(),
        })
        .unwrap();
    run.cleanup().unwrap();
    assert_eq!(
        child.wait_timeout(Duration::from_secs(10)).unwrap(),
        Some(1)
    );
}

#[test]
fn leftover_grants_are_revoked_after_a_crash() {
    let f = fixture();
    let b = backend(&f);
    let run = b.prepare("t-leftover", &policy(&f)).unwrap();
    // Simulates a crash: no cleanup runs.
    std::mem::forget(run);
    let sid = ContainerSid::open("Tamma.Run.t-leftover", ProfileMode::Derived).unwrap();
    assert!(!acl::container_aces(&f.run, sid.psid()).unwrap().is_empty());
    b.revoke_leftovers("t-leftover", &policy(&f)).unwrap();
    assert!(acl::container_aces(&f.run, sid.psid()).unwrap().is_empty());
    assert!(acl::container_aces(&f.scratch, sid.psid())
        .unwrap()
        .is_empty());
}

#[test]
fn the_restricted_fallback_runs_low_integrity_and_is_never_verified() {
    let f = fixture();
    let b = backend(&f);
    let run = b
        .prepare_named(
            "",
            &policy(&f),
            Isolation::RestrictedLowIntegrity,
            Confinement::Unverified(UnverifiedReason::FallbackIsolation),
        )
        .unwrap();
    let out = cmd_in(&run, &f.run, "echo low>low.txt");
    assert_eq!(out.exit_code, Some(0));
    assert!(f.run.join("low.txt").exists());
    let child = run
        .spawn(&Command {
            program: sys().join("cmd.exe"),
            args: os_args(&["/d", "/c", "exit 0"]),
            env: Vec::new(),
            cwd: f.run.clone(),
        })
        .unwrap();
    assert_eq!(
        child.confinement(),
        Confinement::Unverified(UnverifiedReason::FallbackIsolation)
    );
    drop(child);
    run.cleanup().unwrap();
    // The run folder is still ours to write after the label is gone.
    std::fs::write(f.run.join("after.txt"), "ok").unwrap();
}

/// Node.js and Git for Windows where the installers put them (and where CI has them).
fn program_files_tools() -> Vec<PathBuf> {
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let Some(pf) = pf else { return Vec::new() };
    [
        pf.join("nodejs").join("node.exe"),
        pf.join("Git").join("cmd").join("git.exe"),
    ]
    .into_iter()
    .filter(|p| p.is_file())
    .collect()
}

#[test]
fn the_self_test_blocks_files_and_reports_honestly() {
    let f = fixture();
    let b = backend(&f);
    let tools = program_files_tools();
    let report = b.self_test(&f.root.join("scratch"), &tools);
    let codes: Vec<String> = report
        .checks
        .iter()
        .map(|(c, ok)| format!("{}={ok}", c.code()))
        .collect();
    eprintln!(
        "self-test: isolation={} confinement={} tools={} blocked={} [{}]",
        report.isolation.code(),
        report.confinement.code(),
        tools.len(),
        report.tools_blocked,
        codes.join(" ")
    );
    for check in [
        ProbeCheck::ContainerRuns,
        ProbeCheck::RunFolderWritable,
        ProbeCheck::InsideReadable,
        ProbeCheck::WriteOutsideBlocked,
        ProbeCheck::CanaryReadBlocked,
    ] {
        assert_eq!(report.passed(check), Some(true), "{}", check.code());
    }
    let all = report.checks.iter().all(|(_, ok)| *ok);
    assert_eq!(report.confinement.is_verified(), all);
    assert_eq!(b.confinement(), report.confinement);
    if report.isolation == Isolation::AppContainer {
        assert_eq!(report.tools_blocked, 0);
    } else {
        assert_eq!(
            report.confinement,
            Confinement::Unverified(UnverifiedReason::FallbackIsolation)
        );
    }
    // The probe folder is gone, and nothing was left on the scratch root.
    let left: Vec<_> = std::fs::read_dir(f.root.join("scratch"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("sandbox-probe-")
        })
        .collect();
    assert!(left.is_empty());
}

#[test]
fn a_verified_backend_hands_verified_children_and_a_failed_one_does_not() {
    let f = fixture();
    let b = backend(&f);
    let report = b.self_test(&f.root.join("scratch"), &[]);
    let run = b.prepare("t-verified", &policy(&f)).unwrap();
    let child = run
        .spawn(&Command {
            program: sys().join("cmd.exe"),
            args: os_args(&["/d", "/c", "exit 0"]),
            env: Vec::new(),
            cwd: f.run.clone(),
        })
        .unwrap();
    assert_eq!(child.confinement(), report.confinement);
    drop(child);
    run.cleanup().unwrap();

    // A self-test whose probe folder is outside the allowed root can't grant: nothing runs, so
    // nothing is verified.
    let failed = b.self_test(&f.outside, &[]);
    assert!(!failed.confinement.is_verified());
    assert!(!b.confinement().is_verified());
}
