//! Windows-only unit tests: real AppContainer processes, Job Objects and ACEs inside temporary
//! folders.
//!
//! Windows starts no process in an AppContainer whose profile was never registered, and
//! registering one writes to the current user's registry hive. So the tests that start a
//! process run only with `TAMMA_SANDBOX_TEST_PROFILES=1`, which CI sets on its throwaway
//! runners; elsewhere they skip, and nothing touches the registry. Each profile they register
//! is named after a fresh temporary folder and deleted when the test ends, even on a panic.

#![allow(clippy::unwrap_used)]

use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Security::{
    CONTAINER_INHERIT_ACE, INHERITED_ACE, INHERIT_ONLY_ACE, OBJECT_INHERIT_ACE,
};
use windows_sys::Win32::System::JobObjects::{
    JobObjectBasicAccountingInformation, QueryInformationJobObject,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
};
use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, WaitForSingleObject,
};

use super::ffi::{wide, wide_z};
use super::job::Job;
use super::sid::{ContainerSid, ProfileMode};
use super::*;

struct Fixture {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    run: PathBuf,
    scratch: PathBuf,
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    let state = home.join(".tamma");
    let run = state.join("worktrees").join("run-1");
    let scratch = state.join("worktrees").join("scratch").join("run-1");
    let outside = home.join("other-project");
    for d in [&run, &scratch, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    Fixture {
        _tmp: tmp,
        home,
        state,
        run,
        scratch,
        outside,
    }
}

/// Whether tests may register AppContainer profiles (see the module docs).
fn profiles_allowed() -> bool {
    let on = std::env::var("TAMMA_SANDBOX_TEST_PROFILES").as_deref() == Ok("1");
    if !on {
        assert_ne!(
            std::env::var("TAMMA_SANDBOX_REQUIRE_VERIFIED").as_deref(),
            Ok("1"),
            "verified sandbox tests require TAMMA_SANDBOX_TEST_PROFILES=1"
        );
        eprintln!("windows sandbox: TAMMA_SANDBOX_TEST_PROFILES unset, spawn tests skipped");
    }
    on
}

/// A registered run SID whose profile is deleted on drop.
struct TestSid {
    sid: ContainerSid,
    _delete: ContainerSid,
}

impl std::ops::Deref for TestSid {
    type Target = ContainerSid;
    fn deref(&self) -> &ContainerSid {
        &self.sid
    }
}

/// The run's registered SID, or `None` when tests may not register profiles.
fn sid_for(f: &Fixture) -> Option<TestSid> {
    if !profiles_allowed() {
        return None;
    }
    let name = run_container_name(&f.run).unwrap();
    // Made first, so it is in place to delete the profile if the next call panics.
    let delete = ContainerSid::for_cleanup(&name, ProfileMode::Registered).unwrap();
    Some(TestSid {
        sid: ContainerSid::open(&name, ProfileMode::Registered).unwrap(),
        _delete: delete,
    })
}

fn system32() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32")
}

/// Runs `cmd /d /s /c line` in the container and returns its exit code.
fn cmd(sid: &ContainerSid, cwd: &Path, line: &str) -> u32 {
    let job = Job::new().unwrap();
    let (code, _) = cmd_in_job(sid, &job, cwd, line, true);
    code.unwrap()
}

fn cmd_in_job(
    sid: &ContainerSid,
    job: &Job,
    cwd: &Path,
    line: &str,
    wait: bool,
) -> (Option<u32>, std::os::windows::io::OwnedHandle) {
    let program = system32().join("cmd.exe");
    run_in_job(
        sid,
        job,
        cwd,
        &program,
        &["/d", "/s", "/c", line],
        wait,
        None,
    )
}

fn run_in_job(
    sid: &ContainerSid,
    job: &Job,
    cwd: &Path,
    program: &Path,
    args: &[&str],
    wait: bool,
    environment: Option<&[u16]>,
) -> (Option<u32>, OwnedHandle) {
    assert!(program.is_file(), "missing test executable at {program:?}");
    let args: Vec<Vec<u16>> = args.iter().map(|a| a.encode_utf16().collect()).collect();
    let command_line = winplan::command_line(&wide(program.as_os_str()), &args).unwrap();
    let input = std::fs::File::open("NUL").unwrap();
    let mut log = tempfile::tempfile().unwrap();
    let process = spawn::create(
        sid,
        job,
        &wide_z(program.as_os_str()).unwrap(),
        command_line,
        &wide_z(plain(cwd).as_os_str()).unwrap(),
        [
            input.as_raw_handle(),
            log.as_raw_handle(),
            log.as_raw_handle(),
        ],
        environment,
    )
    .unwrap_or_else(|err| panic!("launching {program:?} in {cwd:?}: {err:?}"));
    if !wait {
        return (None, process);
    }
    let waited = unsafe { WaitForSingleObject(process.as_raw_handle(), 30_000) };
    assert_eq!(waited, WAIT_OBJECT_0);
    let mut code = 0u32;
    assert_ne!(
        unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) },
        0
    );
    if code != 0 {
        log.seek(SeekFrom::Start(0)).unwrap();
        let mut output = Vec::new();
        log.read_to_end(&mut output).unwrap();
        eprintln!(
            "{program:?} {args:?} exited {code}: {}",
            String::from_utf8_lossy(&output)
        );
    }
    (Some(code), process)
}

#[test]
fn appcontainer_starts_with_the_explicit_child_environment() {
    let f = fixture();
    let Some(sid) = sid_for(&f) else { return };
    acl::apply(&f.run, sid.psid(), &plan(&f.run, &[])).unwrap();
    let environment = launcher::child_environment(
        &f.scratch,
        [("TAMMA_SANDBOX_EXPLICIT_ENV".to_owned(), "probe".into())],
    )
    .unwrap();
    let job = Job::new().unwrap();
    let (code, _) = run_in_job(
        &sid,
        &job,
        &f.run,
        &system32().join("cmd.exe"),
        &[
            "/d",
            "/s",
            "/c",
            "if [%TAMMA_SANDBOX_EXPLICIT_ENV%]==[probe] echo explicit>explicit.txt",
        ],
        true,
        Some(&environment),
    );
    assert_eq!(code, Some(0));
    assert_eq!(
        std::fs::read_to_string(f.run.join("explicit.txt"))
            .unwrap()
            .trim(),
        "explicit"
    );
    acl::revoke(&f.run, sid.psid()).unwrap();
}

#[test]
fn a_zone_root_cannot_be_a_junction() {
    let f = fixture();
    let git = f.run.join(".git");
    make_junction(&git, &f.outside);
    let name = run_container_name(&f.run).unwrap();
    let sid = ContainerSid::open(&name, ProfileMode::Derived).unwrap();
    let zones = plan(&f.run, &[git]);
    assert_eq!(
        acl::apply(&f.run, sid.psid(), &zones).unwrap_err().op,
        "zone_is_link"
    );
    assert!(acl::our_aces(&f.outside, sid.psid()).unwrap().is_empty());
}

#[test]
fn acl_updates_do_not_need_write_data_or_delete_sharing() {
    let f = fixture();
    let git = f.run.join(".git");
    std::fs::write(&git, "gitdir: elsewhere").unwrap();
    let name = run_container_name(&f.run).unwrap();
    let sid = ContainerSid::open(&name, ProfileMode::Derived).unwrap();
    let zones = plan(&f.run, std::slice::from_ref(&git));
    let _read_lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
        .open(&git)
        .unwrap();
    acl::apply(&f.run, sid.psid(), &zones).unwrap();
    acl::revoke(&f.run, sid.psid()).unwrap();
}

/// Entry point run by the confined deletion test. Exercise the file's DELETE right directly.
#[test]
fn native_delete_probe() {
    let token = super::token::ChildToken::open(unsafe { GetCurrentProcess() }).unwrap();
    if token.is_app_container().unwrap() {
        drop(
            std::fs::OpenOptions::new()
                .access_mode(windows_sys::Win32::Storage::FileSystem::DELETE)
                .open("ok.txt")
                .expect("open the newly created file with DELETE access"),
        );
        std::fs::remove_file("ok.txt").expect("delete an ordinary file created by the container");
    }
}

fn make_junction(link: &Path, target: &Path) {
    let out = std::process::Command::new(system32().join("cmd.exe"))
        .args(["/d", "/c", "mklink", "/J"])
        .arg(plain(link))
        .arg(plain(target))
        .output()
        .unwrap();
    assert!(out.status.success(), "mklink /J failed");
}

const DIR: u32 = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;

/// What a pinned folder (a root, or a folder holding a deny zone) carries.
fn pinned() -> Vec<acl::Seen> {
    vec![
        (ACCESS_ALLOWED_ACE_TYPE, 0, acl::ALLOW_PINNED),
        (ACCESS_ALLOWED_ACE_TYPE, DIR | INHERIT_ONLY_ACE, acl::ALLOW),
    ]
}

fn plan(root: &Path, zones: &[PathBuf]) -> acl::Plan {
    acl::Plan::new(&[root], zones).unwrap()
}

#[test]
fn grants_cover_the_run_tree_but_never_links_or_hard_links_and_revoke_removes_them() {
    let f = fixture();
    std::fs::create_dir_all(f.run.join("src").join("deep")).unwrap();
    std::fs::write(f.run.join("src").join("deep").join("a.txt"), "a").unwrap();
    std::fs::write(f.run.join(".git"), "gitdir: elsewhere").unwrap();
    std::fs::write(f.outside.join("shared.txt"), "s").unwrap();
    std::fs::hard_link(f.outside.join("shared.txt"), f.run.join("linked.txt")).unwrap();
    make_junction(&f.run.join("escape"), &f.outside);

    let Some(sid) = sid_for(&f) else { return };
    let zones = plan(&f.run, &[f.run.join(".git")]);
    acl::apply(&f.run, sid.psid(), &zones).unwrap();
    let aces = |p: &Path| acl::our_aces(p, sid.psid()).unwrap();

    // The root can't be deleted or renamed itself; everything under it gets the full allow.
    assert_eq!(aces(&f.run), pinned());
    assert_eq!(
        aces(&f.run.join("src").join("deep")),
        vec![(ACCESS_ALLOWED_ACE_TYPE, DIR, acl::ALLOW)]
    );
    assert_eq!(
        aces(&f.run.join("src").join("deep").join("a.txt")),
        vec![(ACCESS_ALLOWED_ACE_TYPE, 0, acl::ALLOW)]
    );
    // The zone's package SID has read/execute only.
    assert_eq!(
        aces(&f.run.join(".git")),
        vec![(ACCESS_ALLOWED_ACE_TYPE, 0, acl::ALLOW_READ_ONLY)]
    );
    // The junction's target and the hard-linked file are outside the run: untouched.
    assert!(aces(&f.outside).is_empty());
    assert!(aces(&f.outside.join("shared.txt")).is_empty());
    assert!(aces(&f.run.join("linked.txt")).is_empty());
    // Nothing above the run either.
    assert!(aces(f.run.parent().unwrap()).is_empty());
    // Granting again changes nothing.
    let again = acl::apply(&f.run, sid.psid(), &zones).unwrap();
    assert_eq!(again.changed, 0);

    // A file the container makes inherits the grant; revoking removes that too.
    assert_eq!(cmd(&sid, &f.run, "echo made>made.txt"), 0);
    // Windows can copy a parent ACE into the new DACL without retaining the inheritance
    // marker. The resulting access mask is what matters here.
    let mut made = aces(&f.run.join("made.txt"));
    for (_, flags, _) in &mut made {
        *flags &= !INHERITED_ACE;
    }
    assert_eq!(made, vec![(ACCESS_ALLOWED_ACE_TYPE, 0, acl::ALLOW)]);
    acl::revoke(&f.run, sid.psid()).unwrap();
    for p in [
        f.run.clone(),
        f.run.join(".git"),
        f.run.join("src").join("deep").join("a.txt"),
        f.run.join("made.txt"),
    ] {
        assert!(aces(&p).is_empty());
    }
}

#[test]
fn the_container_writes_only_its_run_and_cannot_touch_a_deny_zone() {
    let f = fixture();
    std::fs::write(f.run.join(".git"), "gitdir: elsewhere").unwrap();
    std::fs::write(f.outside.join("notes.txt"), "tamma-test-notes").unwrap();
    let Some(sid) = sid_for(&f) else { return };
    let helper = f.scratch.join("acl-test.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &helper).unwrap();
    acl::apply(&f.scratch, sid.psid(), &plan(&f.scratch, &[])).unwrap();
    acl::apply(&f.run, sid.psid(), &plan(&f.run, &[f.run.join(".git")])).unwrap();

    assert_eq!(cmd(&sid, &f.run, "echo inside>ok.txt"), 0);
    assert!(std::fs::read_to_string(f.run.join("ok.txt"))
        .unwrap()
        .contains("inside"));
    // The new file inherits DELETE. Its parent cannot grant FILE_DELETE_CHILD while it
    // holds .git. Check deletion in the same AppContainer through the native file API.
    let created = f.run.join("ok.txt");
    let grant = acl::our_aces(&created, sid.psid()).unwrap();
    assert_eq!(grant.len(), 1);
    assert_eq!(grant[0].2, acl::ALLOW);
    assert!(!std::fs::metadata(&created)
        .unwrap()
        .permissions()
        .readonly());
    let job = Job::new().unwrap();
    let (code, _) = run_in_job(
        &sid,
        &job,
        &f.run,
        &plain(&helper),
        &[
            "--exact",
            "windows::tests::native_delete_probe",
            "--nocapture",
        ],
        true,
        None,
    );
    if code != Some(0) {
        let output = std::process::Command::new(system32().join("icacls.exe"))
            .arg(plain(&created))
            .output()
            .unwrap();
        eprintln!(
            "ordinary file DACL: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    assert_eq!(code, Some(0));
    assert!(!f.run.join("ok.txt").exists());

    assert_eq!(cmd(&sid, &f.run, "echo inside>ok.txt"), 0);
    if cmd(&sid, &f.run, r"del /q .\ok.txt") == 0 {
        assert!(!created.exists());
    } else {
        eprintln!("cmd.exe refused to delete the file after the native API succeeded");
    }

    // `run` is `<home>\.tamma\worktrees\run-1`; `outside` is `<home>\other-project`.
    let _ = cmd(&sid, &f.run, r"echo x>..\..\..\other-project\w.txt");
    assert!(!f.outside.join("w.txt").exists(), "wrote outside the run");
    let _ = cmd(
        &sid,
        &f.run,
        r"copy /y ..\..\..\other-project\notes.txt stolen.txt",
    );
    assert!(!f.run.join("stolen.txt").exists(), "read outside the run");

    // `.git` can be read but not written, replaced, renamed or deleted.
    assert_eq!(cmd(&sid, &f.run, "type .git"), 0);
    let _ = cmd(&sid, &f.run, "echo x>>.git");
    let _ = cmd(&sid, &f.run, "del /f .git");
    let _ = cmd(&sid, &f.run, "ren .git moved");
    let _ = cmd(&sid, &f.run, "echo x>new& move /y new .git");
    assert_eq!(
        std::fs::read_to_string(f.run.join(".git")).unwrap(),
        "gitdir: elsewhere"
    );
    assert!(!f.run.join("moved").exists());
    acl::revoke(&f.run, sid.psid()).unwrap();
    acl::revoke(&f.scratch, sid.psid()).unwrap();
}

#[test]
fn a_git_folder_stays_read_only_inside_and_folders_holding_one_stay_put() {
    let f = fixture();
    let git = f.run.join(".git");
    std::fs::create_dir_all(git.join("objects").join("ab")).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main").unwrap();
    std::fs::write(git.join("objects").join("ab").join("cd"), "blob").unwrap();
    // A nested project with its own `.git` file: `pkg` holds a zone, so it is pinned too.
    std::fs::create_dir_all(f.run.join("pkg")).unwrap();
    std::fs::write(f.run.join("pkg").join(".git"), "gitdir: elsewhere").unwrap();
    std::fs::create_dir_all(f.run.join("plain")).unwrap();
    let Some(sid) = sid_for(&f) else { return };
    let zones = plan(&f.run, &[git.clone(), f.run.join("pkg").join(".git")]);
    acl::apply(&f.run, sid.psid(), &zones).unwrap();
    let aces = |p: &Path| acl::our_aces(p, sid.psid()).unwrap();

    // The read-only grant covers the entire zone.
    let read_only_dir = vec![(ACCESS_ALLOWED_ACE_TYPE, DIR, acl::ALLOW_READ_ONLY)];
    assert_eq!(aces(&git), read_only_dir);
    assert_eq!(aces(&git.join("objects").join("ab")), read_only_dir);
    assert_eq!(
        aces(&git.join("objects").join("ab").join("cd")),
        vec![(ACCESS_ALLOWED_ACE_TYPE, 0, acl::ALLOW_READ_ONLY)]
    );
    assert_eq!(aces(&f.run.join("pkg")), pinned());

    assert_eq!(cmd(&sid, &f.run, r"type .git\HEAD"), 0);
    let _ = cmd(&sid, &f.run, r"echo x>>.git\HEAD");
    let _ = cmd(&sid, &f.run, r"echo x>.git\new");
    let _ = cmd(&sid, &f.run, r"echo x>.git\objects\ab\new");
    let _ = cmd(&sid, &f.run, r"del /f /q .git\objects\ab\cd");
    let _ = cmd(&sid, &f.run, "rd /s /q .git");
    let _ = cmd(&sid, &f.run, "ren .git moved");
    let _ = cmd(&sid, &f.run, "ren pkg moved-pkg");
    assert_eq!(
        std::fs::read_to_string(git.join("HEAD")).unwrap(),
        "ref: refs/heads/main"
    );
    assert!(!git.join("new").exists());
    assert!(!git.join("objects").join("ab").join("new").exists());
    assert!(git.join("objects").join("ab").join("cd").exists());
    assert!(f.run.join("pkg").join(".git").exists());
    assert!(!f.run.join("moved").exists() && !f.run.join("moved-pkg").exists());
    // An ordinary folder can still be renamed.
    assert_eq!(cmd(&sid, &f.run, "ren plain renamed"), 0);
    assert!(f.run.join("renamed").is_dir());

    // Walking the zone again (each spawn does) changes nothing.
    assert_eq!(acl::mark_zone(&git, sid.psid(), &zones).unwrap().changed, 0);
    acl::revoke(&f.run, sid.psid()).unwrap();
}

#[test]
fn a_non_tamma_allow_does_not_restore_write_access_to_a_zone() {
    let f = fixture();
    let git = f.run.join(".git");
    std::fs::write(&git, "gitdir: elsewhere").unwrap();
    let Some(sid) = sid_for(&f) else { return };
    let zones = plan(&f.run, std::slice::from_ref(&git));
    acl::apply(&f.run, sid.psid(), &zones).unwrap();
    // Even a normal-user write grant doesn't give the AppContainer package write access.
    let out = std::process::Command::new(system32().join("icacls.exe"))
        .arg(plain(&git))
        .args(["/grant", "*S-1-1-0:(M)"])
        .output()
        .unwrap();
    assert!(out.status.success());
    acl::mark_zone(&git, sid.psid(), &zones).unwrap();
    assert_eq!(
        acl::our_aces(&git, sid.psid()).unwrap(),
        zones.expect(&git, false).unwrap()
    );
    let _ = cmd(&sid, &f.run, "echo x>>.git");
    assert_eq!(std::fs::read_to_string(&git).unwrap(), "gitdir: elsewhere");
    // An allow for all packages can grant write access on the package side. Stop before
    // spawning and preserve the foreign ACE, rather than rewriting someone else's grant.
    let out = std::process::Command::new(system32().join("icacls.exe"))
        .arg(plain(&git))
        .args(["/grant", "*S-1-15-2-1:(M)"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        acl::mark_zone(&git, sid.psid(), &zones).unwrap_err().op,
        "conflicting_package_grant"
    );
    acl::revoke(&f.run, sid.psid()).unwrap();
}

#[test]
fn parent_acl_updates_cannot_give_a_zone_an_inherited_write_grant() {
    let f = fixture();
    let git = f.run.join(".git");
    let ordinary = f.run.join("ordinary.txt");
    std::fs::write(&git, "gitdir: elsewhere").unwrap();
    std::fs::write(&ordinary, "ordinary file").unwrap();
    let name = run_container_name(&f.run).unwrap();
    let sid = ContainerSid::open(&name, ProfileMode::Derived).unwrap();
    let zones = plan(&f.run, std::slice::from_ref(&git));
    acl::apply(&f.run, sid.psid(), &zones).unwrap();

    let out = std::process::Command::new(system32().join("icacls.exe"))
        .arg(plain(&f.run))
        .args(["/grant", "*S-1-15-2-1:(OI)(CI)(F)"])
        .output()
        .unwrap();
    assert!(out.status.success(), "icacls failed: {:?}", out);
    assert_eq!(
        acl::grant_matches(
            &ordinary,
            sid.psid(),
            &zones.expect(&ordinary, false).unwrap()
        )
        .unwrap_err()
        .op,
        "conflicting_package_grant"
    );
    assert!(acl::grant_matches(&git, sid.psid(), &zones.expect(&git, false).unwrap()).unwrap());
    acl::revoke(&f.run, sid.psid()).unwrap();
}

#[test]
fn plans_refuse_paths_they_cannot_compare() {
    let f = fixture();
    assert!(acl::Plan::new(&[&f.run], &[PathBuf::from(r"\\server\share\.git")]).is_err());
    assert!(acl::Plan::new(&[Path::new(r"relative\run")], &[]).is_err());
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
fn children_pass_the_per_spawn_check_stay_in_the_job_and_die_with_it() {
    let f = fixture();
    let Some(sid) = sid_for(&f) else { return };
    acl::apply(&f.run, sid.psid(), &plan(&f.run, &[])).unwrap();
    let job = Job::new().unwrap();
    let (_, process) = cmd_in_job(
        &sid,
        &job,
        &f.run,
        "cmd /d /c for /l %i in (1,1,2000000000) do @rem",
        false,
    );
    // The check passes again on the running child.
    spawn::check(&sid, &process, &job).unwrap();
    // Another container's SID does not, nor another job.
    let other =
        ContainerSid::open("Tamma.Run.00000000-0000000000000001", ProfileMode::Derived).unwrap();
    assert_eq!(
        spawn::check(&other, &process, &job).unwrap_err().op,
        "check_wrong_container"
    );
    let other_job = Job::new().unwrap();
    assert_eq!(
        spawn::check(&sid, &process, &other_job).unwrap_err().op,
        "check_not_in_job"
    );
    let mut seen = 0;
    for _ in 0..100 {
        seen = active_processes(&job);
        if seen >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(seen >= 2, "the grandchild is not in the job");
    drop(job);
    let waited = unsafe { WaitForSingleObject(process.as_raw_handle(), 10_000) };
    assert_eq!(waited, WAIT_OBJECT_0, "the child outlived its job");
    acl::revoke(&f.run, sid.psid()).unwrap();
}

#[test]
fn grant_targets_must_be_strictly_inside_the_state_root() {
    let f = fixture();
    let ok = checked_targets(&f.state, &f.home, &f.run, &f.scratch).unwrap();
    assert_eq!(ok.0, std::fs::canonicalize(&f.run).unwrap());
    assert_eq!(
        checked_targets(&f.state, &f.home, &f.outside, &f.scratch),
        Err(OsError::new("grant_outside_allowed_root"))
    );
    assert_eq!(
        checked_targets(&f.state, &f.home, &f.state, &f.scratch),
        Err(OsError::new("grant_outside_allowed_root"))
    );
    // Tamma's sandbox folder holds the canary: never granted.
    std::fs::create_dir_all(f.state.join("sandbox")).unwrap();
    std::fs::write(f.state.join("sandbox").join("canary"), "c").unwrap();
    assert_eq!(
        checked_targets(&f.state, &f.home, &f.state.join("sandbox"), &f.scratch),
        Err(OsError::new("grant_covers_protected"))
    );
    // One target inside the other mixes two grant plans: refused.
    std::fs::create_dir_all(f.run.join("nested")).unwrap();
    assert_eq!(
        checked_targets(&f.state, &f.home, &f.run, &f.run.join("nested")),
        Err(OsError::new("grant_targets_nested"))
    );
    // A junction inside the state root that points outside resolves to its target.
    make_junction(&f.state.join("sneaky"), &f.outside);
    assert_eq!(
        checked_targets(&f.state, &f.home, &f.state.join("sneaky"), &f.scratch),
        Err(OsError::new("grant_outside_allowed_root"))
    );
}

fn os(items: &[&str]) -> Vec<std::ffi::OsString> {
    items.iter().map(|s| (*s).into()).collect()
}

#[test]
fn the_launcher_only_starts_the_probe_in_a_checking_mode() {
    let head = [
        "--profile",
        "derived",
        "--state-root",
        r"D:\Profiles\dev\.tamma",
        "--home",
        r"D:\Profiles\dev",
        "--run-root",
        r"D:\Profiles\dev\.tamma\worktrees\run-1",
        "--scratch",
        r"D:\Profiles\dev\.tamma\worktrees\scratch\run-1",
        "--deny-write",
        r"D:\Profiles\dev\.tamma\worktrees\run-1\.git",
        "--",
    ];
    let with = |tail: &[&str]| {
        let mut v = head.to_vec();
        v.extend_from_slice(tail);
        launcher::parse(&os(&v))
    };
    let good = with(&[
        r"C:\Tamma\tammad.exe",
        MARKER,
        VERSION,
        "run",
        "--nonce",
        "x",
    ])
    .unwrap();
    assert_eq!(good.profile, ProfileMode::Derived);
    assert_eq!(good.deny_write.len(), 1);
    assert!(with(&[r"C:\Tamma\tammad.exe", MARKER, VERSION, "noop"]).is_some());
    // Never itself again, never another program, never a relative path.
    assert!(with(&[r"C:\Tamma\tammad.exe", MARKER, VERSION, LAUNCH]).is_none());
    assert!(with(&[r"C:\Windows\System32\cmd.exe", "/c", "echo", "hi"]).is_none());
    assert!(with(&["tammad.exe", MARKER, VERSION, "run"]).is_none());
    // Relative folders and unknown flags are refused.
    let mut rel = os(&head);
    rel[7] = r"worktrees\run-1".into();
    rel.extend(os(&[r"C:\Tamma\tammad.exe", MARKER, VERSION, "run"]));
    assert!(launcher::parse(&rel).is_none());
    let mut extra = os(&["--surprise", "1"]);
    extra.extend(os(&head));
    extra.extend(os(&[r"C:\Tamma\tammad.exe", MARKER, VERSION, "run"]));
    assert!(launcher::parse(&extra).is_none());
}
