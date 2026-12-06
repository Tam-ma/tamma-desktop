//! Storage sizes on a temp state root, the background cache, every clear and its event, and
//! the durable data that has no clear path.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use tamma_core::Seq;
use tamma_store::{EventQuery, Retention, Store};

use super::sections::QUIET;
use super::*;

/// 64 KiB: on APFS, ext4 and NTFS a written file this size takes exactly this much.
const CHUNK: usize = 64 * 1024;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    finished: Arc<Mutex<HashSet<String>>>,
    busy: Arc<AtomicBool>,
    workspace: Option<Arc<tamma_git::Workspace>>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
        let store = Store::open(&root, Default::default()).unwrap();
        Fixture {
            root: root.path().to_path_buf(),
            _dir: dir,
            store,
            finished: Arc::default(),
            busy: Arc::default(),
            workspace: None,
        }
    }

    fn locations(&self) -> Locations {
        let finished = self.finished.clone();
        let busy = self.busy.clone();
        Locations {
            root: self.root.clone(),
            store: self.store.clone(),
            workspace: self.workspace.clone(),
            finished: Arc::new(move || finished.lock().unwrap().clone()),
            agents_busy: Arc::new(move || busy.load(Ordering::Relaxed)),
        }
    }

    fn storage(&self) -> Arc<Storage> {
        let storage = Arc::new(Storage::default());
        for s in shipped_sections(&self.locations()) {
            storage.register(s);
        }
        storage
    }

    fn path(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.root.clone(), |p, s| p.join(s))
    }

    /// Writes `n` chunks at `rel`.
    fn write(&self, rel: &str, n: usize) -> PathBuf {
        let p = self.path(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, vec![7u8; n * CHUNK]).unwrap();
        p
    }

    /// Writes one chunk at `rel`, last changed long before [`QUIET`].
    fn write_old(&self, rel: &str) -> PathBuf {
        let p = self.write(rel, 1);
        let old = SystemTime::now() - QUIET - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(old)
            .unwrap();
        p
    }

    fn finish(&self, run: &str) {
        self.finished.lock().unwrap().insert(run.to_owned());
    }

    fn cleared_events(&self) -> Vec<Value> {
        let page = self.store.read_page(&EventQuery::after(Seq::ZERO)).unwrap();
        page.events
            .into_iter()
            .filter(|e| e.event_type.as_str() == CLEARED_EVENT)
            .map(|e| e.payload)
            .collect()
    }
}

fn section<'a>(report: &'a Report, id: &str) -> &'a SectionReport {
    report.sections.iter().find(|s| s.id == id).unwrap()
}

fn row<'a>(report: &'a Report, sec: &str, id: &str) -> &'a Row {
    section(report, sec)
        .rows
        .iter()
        .find(|r| r.id == id)
        .unwrap()
}

fn measure(storage: &Storage) -> Report {
    storage.measure(&AtomicBool::new(false)).unwrap()
}

#[test]
fn sizes_of_a_state_root_with_known_files() {
    let fx = Fixture::new();
    fx.write("logs/tammad.jsonl", 1);
    fx.write("logs/tammad.jsonl.1", 2);
    fx.write("worktrees/scratch/wt-1/a", 1);
    fx.write("workflows/runs/run-1/tmp/t", 3);
    fx.write("workflows/runs/run-1/evidence/e", 1);
    fx.write("sandbox/launchers/l.json", 1);
    fx.write("providers/acct/xdg/cache/c", 2);
    fx.write("providers/acct/home/h", 1);
    fx.write("workflows/workflows.sqlite", 1);
    // A hard link is counted once.
    let a = fx.write("connectors/tmp/a", 1);
    std::fs::hard_link(&a, fx.path("connectors/tmp/b")).unwrap();
    fx.store
        .put_blob(&vec![1u8; 1000], Retention::Required)
        .unwrap();
    fx.store
        .put_blob(&vec![2u8; 500], Retention::Expendable)
        .unwrap();

    let report = measure(&fx.storage());
    let ids: Vec<_> = report.sections.iter().map(|s| s.id).collect();
    assert_eq!(
        ids,
        [
            "event_store",
            "blobs",
            "checkpoints",
            "worktrees",
            "scratch",
            "sandbox",
            "logs",
            "render_cache",
            "provider_tools",
            "databases",
            "context_store"
        ]
    );
    let c = CHUNK as u64;
    assert_eq!(row(&report, "logs", "daemon_log").bytes, c);
    assert_eq!(row(&report, "logs", "old_logs").bytes, 2 * c);
    assert_eq!(row(&report, "scratch", "worktree_scratch").bytes, c);
    assert_eq!(row(&report, "scratch", "run_temp").bytes, 3 * c);
    assert_eq!(row(&report, "scratch", "connector_temp").bytes, c);
    assert_eq!(row(&report, "scratch", "connector_temp").files, 1);
    assert_eq!(row(&report, "render_cache", "run_evidence").bytes, c);
    assert_eq!(row(&report, "sandbox", "launchers").bytes, c);
    assert_eq!(row(&report, "provider_tools", "cache:acct").bytes, 2 * c);
    assert_eq!(row(&report, "provider_tools", "account:acct").bytes, c);
    assert_eq!(row(&report, "databases", "workflows").bytes, c);
    assert_eq!(row(&report, "blobs", "required").bytes, 1000);
    assert_eq!(row(&report, "blobs", "expendable").bytes, 500);
    assert_eq!(
        row(&report, "logs", "daemon_log").path.as_deref(),
        Some(fx.path("logs/tammad.jsonl").display().to_string().as_str())
    );

    // The event store: kept forever, with its counts.
    let events = section(&report, "event_store");
    assert!(events.kept_forever);
    assert!(events.rows[0].durable && events.rows[0].clear_action.is_none());
    assert!(events.rows[0].bytes > 0);
    assert!(events.detail["events"].is_u64());
    assert!(events.detail["growth"]["days_7"]["events"].is_u64());
    assert!(events.detail["families"].is_array());

    // Without a workspace, worktrees and checkpoints say so.
    assert_eq!(
        section(&report, "worktrees").status,
        SectionStatus::Unavailable
    );
    assert_eq!(
        section(&report, "checkpoints").status,
        SectionStatus::Unavailable
    );
    // The context store is planned, with what it will report.
    let ctx = section(&report, "context_store");
    assert_eq!(ctx.status, SectionStatus::Planned);
    assert_eq!(ctx.detail["fields"].as_array().unwrap().len(), 12);

    // Sections add up to the total.
    let sum: u64 = report.sections.iter().map(|s| s.bytes).sum();
    assert_eq!(report.total_bytes, sum);
    for s in &report.sections {
        assert_eq!(s.bytes, s.rows.iter().map(|r| r.bytes).sum::<u64>());
    }
}

#[test]
fn a_walk_stops_when_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..600 {
        std::fs::write(dir.path().join(format!("f{i}")), b"x").unwrap();
    }
    assert_eq!(
        walk::usage(dir.path(), &AtomicBool::new(true)),
        Err(Cancelled)
    );
    assert_eq!(
        walk::usage(dir.path(), &AtomicBool::new(false))
            .unwrap()
            .files,
        600
    );
    // A missing path is empty, and clearing it frees nothing.
    let missing = dir.path().join("nope");
    assert_eq!(
        walk::usage(&missing, &AtomicBool::new(false)).unwrap(),
        Usage::default()
    );
    assert_eq!(
        walk::remove(dir.path(), &missing).unwrap(),
        Usage::default()
    );
    assert_eq!(walk::empty(dir.path(), &missing).unwrap(), Usage::default());
    // Nothing outside the root, or the root itself, is ever cleared.
    for outside in [
        PathBuf::from("/etc"),
        dir.path().to_path_buf(),
        dir.path().join("a/../../b"),
    ] {
        assert!(
            walk::check_inside(dir.path(), &outside, false).is_err(),
            "{}",
            outside.display()
        );
    }
    // A file where a folder should be refuses; so does a folder that can't be read.
    std::fs::write(dir.path().join("file"), b"x").unwrap();
    assert!(walk::check_inside(dir.path(), &dir.path().join("file/x"), false).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = dir.path().join("locked");
        std::fs::create_dir_all(locked.join("in")).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let err = walk::check_inside(dir.path(), &locked.join("in/x"), false);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            err.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
}

/// A section that counts its measurements and honours cancellation.
#[derive(Debug, Default)]
struct Counting {
    calls: AtomicU64,
}

impl Section for Counting {
    fn id(&self) -> &'static str {
        "context_store"
    }

    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled);
        }
        let n = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(SectionReport::measured(
            "context_store",
            vec![Row::new("n", "test", Usage { bytes: n, files: 0 })],
        ))
    }
}

type Jobs = Vec<Box<dyn FnOnce() + Send>>;

#[test]
fn reports_come_from_the_cache_and_refresh_replaces_a_running_measurement() {
    let storage = Arc::new(Storage::default());
    let counting = Arc::new(Counting::default());
    storage.register(counting.clone());
    let mut jobs: Jobs = Vec::new();

    // Nothing measured yet: the read starts a measurement and answers at once.
    let first = storage.report(|j| jobs.push(j));
    assert!(first["report"].is_null());
    assert_eq!(first["measuring"], true);
    assert_eq!(jobs.len(), 1);
    // While it runs, reads start nothing new.
    let again = storage.report(|_| panic!("must not start a second measurement"));
    assert_eq!(again["measuring"], true);
    (jobs.pop().unwrap())();
    let done = storage.report(|_| panic!("a fresh report must not be measured again"));
    assert_eq!(done["measuring"], false);
    assert_eq!(done["report"]["total_bytes"], 1);
    assert!(done["report"]["measured_at"].is_string());
    assert_eq!(counting.calls.load(Ordering::Relaxed), 1);

    // Refresh twice: the first refresh is cancelled and its result never stored.
    storage.start(true, |j| jobs.push(j));
    storage.start(true, |j| jobs.push(j));
    let newer = jobs.pop().unwrap();
    let older = jobs.pop().unwrap();
    newer();
    older();
    let after = storage.report(|_| panic!("fresh"));
    assert_eq!(after["report"]["total_bytes"], 2);
    assert_eq!(counting.calls.load(Ordering::Relaxed), 2);
    // A start without restart keeps a running one.
    assert!(storage.start(true, |j| jobs.push(j)));
    assert!(storage.start(false, |_| panic!("keeps the running one")));

    // Stopping the daemon cancels the running measurement; it stores nothing.
    storage.cancel();
    (jobs.pop().unwrap())();
    assert_eq!(
        storage.report(|_| panic!("fresh"))["report"]["total_bytes"],
        2
    );
}

#[test]
fn another_store_replaces_the_placeholder_section_by_registering() {
    let fx = Fixture::new();
    let storage = fx.storage();
    assert_eq!(
        section(&measure(&storage), "context_store").status,
        SectionStatus::Planned
    );
    storage.register(Arc::new(Counting::default()));
    let report = measure(&storage);
    let ctx = section(&report, "context_store");
    assert_eq!(ctx.status, SectionStatus::Measured);
    assert_eq!(ctx.rows[0].bytes, 1);
    assert_eq!(
        report
            .sections
            .iter()
            .filter(|s| s.id == "context_store")
            .count(),
        1
    );
}

/// Every path in `keep` still exists.
fn assert_kept(keep: &[&Path]) {
    for p in keep {
        assert!(p.exists(), "{} must be kept", p.display());
    }
}

#[test]
fn each_clear_removes_only_its_target_and_records_it() {
    let fx = Fixture::new();
    fx.finish("run-done");
    let live_log = fx.write("logs/tammad.jsonl", 1);
    let old_log = fx.write("logs/tammad.jsonl.1", 1);
    let setup_old = fx.write_old("worktrees/setup-logs/wt-gone.log");
    let setup_fresh = fx.write("worktrees/setup-logs/wt-new.log", 1);
    let xcode_old = fx.write_old("native/xcode-logs/build.log");
    let tmp_done = fx.write("workflows/runs/run-done/tmp/t", 1);
    let tmp_live = fx.write("workflows/runs/run-live/tmp/t", 1);
    let ev_done = fx.write("workflows/runs/run-done/evidence/e", 1);
    let ev_live = fx.write("workflows/runs/run-live/evidence/e", 1);
    let snap_done = fx.write("workflows/design-snapshots/run-done.0a1b/s", 1);
    let snap_live = fx.write("workflows/design-snapshots/run-live.0a1b/s", 1);
    let thread_old = fx.write_old("threads/scratch/th-1/x");
    let connector_fresh = fx.write("connectors/tmp/c", 1);
    let wt_tmp_old = fx.write_old("worktrees/.tmp/partial");
    let wt_scratch_old = fx.write_old("worktrees/scratch/wt-gone/x");
    let launcher = fx.write("sandbox/launchers/l.json", 1);
    let self_test = fx.write_old("sandbox/self-test-abc/run");
    let canary = fx.write("sandbox/canary", 1);
    let cache = fx.write("providers/acct/xdg/cache/c", 1);
    let tmp = fx.write("providers/acct/tmp/t", 1);
    let home = fx.write("providers/acct/home/sign-in", 1);
    let workflows_db = fx.write("workflows/workflows.sqlite", 1);
    let storage = fx.storage();
    let all: Vec<PathBuf> = vec![
        live_log.clone(),
        old_log.clone(),
        setup_old.clone(),
        setup_fresh.clone(),
        xcode_old.clone(),
        tmp_done.clone(),
        tmp_live.clone(),
        ev_done.clone(),
        ev_live.clone(),
        snap_done.clone(),
        snap_live.clone(),
        thread_old.clone(),
        connector_fresh.clone(),
        wt_tmp_old.clone(),
        wt_scratch_old.clone(),
        launcher.clone(),
        self_test.clone(),
        canary.clone(),
        cache.clone(),
        tmp.clone(),
        home.clone(),
        workflows_db.clone(),
    ];
    // (section, row, what goes)
    let cases: Vec<(&str, &str, Vec<&PathBuf>)> = vec![
        ("logs", "old_logs", vec![&old_log]),
        ("logs", "setup_logs", vec![&setup_old]),
        ("logs", "xcode_logs", vec![&xcode_old]),
        ("scratch", "run_temp", vec![&tmp_done]),
        ("scratch", "design_snapshots", vec![&snap_done]),
        ("scratch", "thread_scratch", vec![&thread_old]),
        ("scratch", "connector_temp", vec![]),
        ("scratch", "worktree_temp", vec![&wt_tmp_old]),
        ("scratch", "worktree_scratch", vec![&wt_scratch_old]),
        ("sandbox", "self_tests", vec![&self_test]),
        ("render_cache", "run_evidence", vec![&ev_done]),
    ];
    let mut gone: Vec<PathBuf> = Vec::new();
    for (sec, r, removes) in &cases {
        let plan = storage.plan(sec, r).unwrap();
        assert_eq!(
            plan.paths.len(),
            removes.len(),
            "{sec}/{r}: {:?}",
            plan.paths
        );
        assert_eq!(plan.bytes, removes.len() as u64 * CHUNK as u64, "{sec}/{r}");
        let out = storage
            .clear_and_record(&fx.store, sec, r, "person", |_| {})
            .unwrap();
        assert_eq!(out["bytes_freed"], plan.bytes, "{sec}/{r}");
        gone.extend(removes.iter().map(|p| (*p).clone()));
        for p in &all {
            let should_exist = !gone.iter().any(|g| p == g);
            assert_eq!(p.exists(), should_exist, "{sec}/{r}: {}", p.display());
        }
    }

    // The live service log is emptied in place, never removed.
    storage
        .clear_and_record(&fx.store, "logs", "daemon_log", "person", |_| {})
        .unwrap();
    assert_eq!(std::fs::metadata(&live_log).unwrap().len(), 0);

    // Launch files and tool caches go only while no agent runs.
    fx.busy.store(true, Ordering::Relaxed);
    assert!(storage
        .plan("sandbox", "launchers")
        .unwrap()
        .paths
        .is_empty());
    assert!(matches!(
        storage.plan("provider_tools", "cache:acct"),
        Err(ClearError::Active(_))
    ));
    assert_kept(&[&launcher, &cache]);
    fx.busy.store(false, Ordering::Relaxed);
    storage
        .clear_and_record(&fx.store, "sandbox", "launchers", "person", |_| {})
        .unwrap();
    assert!(!launcher.exists());
    let out = storage
        .clear_and_record(&fx.store, "provider_tools", "cache:acct", "policy", |_| {})
        .unwrap();
    assert_eq!(out["bytes_freed"], 2 * CHUNK as u64);
    assert!(!cache.exists() && !tmp.exists());
    // The cache folders stay for the tool; the account's sign-in is kept.
    assert!(fx.path("providers/acct/xdg/cache").is_dir());
    assert_kept(&[
        &home,
        &canary,
        &workflows_db,
        &tmp_live,
        &ev_live,
        &snap_live,
        &setup_fresh,
        &connector_fresh,
    ]);

    // One act-only event per clear: the action and counts, never a path.
    let events = fx.cleared_events();
    assert_eq!(events.len(), cases.len() + 3);
    let first = &events[0];
    assert_eq!(first["action"], "storage.clear.logs");
    assert_eq!(first["section"], "logs");
    assert_eq!(first["kind"], "old_logs");
    assert_eq!(first["bytes_freed"], CHUNK as u64);
    assert_eq!(first["items_removed"], 1);
    assert_eq!(first["by"], "person");
    assert_eq!(events.last().unwrap()["by"], "policy");
    let root = fx.root.display().to_string();
    for e in &events {
        assert!(!e.to_string().contains(&root), "no paths in events: {e}");
    }
    let actions: HashSet<&str> = events.iter().filter_map(|e| e["action"].as_str()).collect();
    assert_eq!(
        actions,
        HashSet::from([
            "storage.clear.logs",
            "storage.clear.scratch",
            "storage.clear.sandbox",
            "storage.clear.render_cache",
            "storage.clear.provider_cache",
        ])
    );
}

/// An agent writes inside its tool's cache and its run's temp folder, so it could swap a folder
/// for a link to somewhere else. Clearing refuses to reach through any link.
#[cfg(unix)]
#[test]
fn a_clear_never_reaches_through_a_link() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    fx.finish("run-done");
    let outside = fx._dir.path().join("outside");
    std::fs::create_dir_all(outside.join("run-done/tmp")).unwrap();
    let precious = outside.join("precious");
    std::fs::write(&precious, b"keep").unwrap();
    let run_file = outside.join("run-done/tmp/precious");
    std::fs::write(&run_file, b"keep").unwrap();

    // The tool's cache folder is a link out of Tamma's folder.
    std::fs::create_dir_all(fx.path("providers/acct/xdg")).unwrap();
    symlink(&outside, fx.path("providers/acct/xdg/cache")).unwrap();
    // The runs folder is a link, so a finished run's `tmp` lands outside.
    std::fs::create_dir_all(fx.path("workflows")).unwrap();
    symlink(&outside, fx.path("workflows/runs")).unwrap();
    // The service log is a link to a file outside.
    std::fs::create_dir_all(fx.path("logs")).unwrap();
    symlink(&precious, fx.path("logs/tammad.jsonl")).unwrap();

    let storage = fx.storage();
    for (sec, r) in [
        ("provider_tools", "cache:acct"),
        ("scratch", "run_temp"),
        ("logs", "daemon_log"),
    ] {
        let err = storage
            .clear_and_record(&fx.store, sec, r, "person", |_| {})
            .unwrap_err();
        assert!(matches!(err, ClearError::Failed(_)), "{sec}/{r}: {err:?}");
    }
    assert_eq!(std::fs::read(&precious).unwrap(), b"keep");
    assert_eq!(std::fs::read(&run_file).unwrap(), b"keep");
    assert!(
        fx.cleared_events().is_empty(),
        "a refused clear records nothing"
    );

    // A link that is itself an entry is never listed, so nothing goes through it.
    std::fs::remove_file(fx.path("logs/tammad.jsonl")).unwrap();
    symlink(&outside, fx.path("logs/old-link")).unwrap();
    assert!(storage.plan("logs", "old_logs").unwrap().paths.is_empty());
    assert!(std::fs::symlink_metadata(fx.path("logs/old-link")).is_ok());
}

#[test]
fn clearing_expendable_blobs_keeps_required_ones() {
    let fx = Fixture::new();
    let keep = fx.store.put_blob(b"document", Retention::Required).unwrap();
    fx.store
        .put_blob(b"scrollback", Retention::Expendable)
        .unwrap();
    let storage = fx.storage();
    assert!(matches!(
        storage.plan("blobs", "required"),
        Err(ClearError::NotClearable(_))
    ));
    let plan = storage.plan("blobs", "expendable").unwrap();
    assert_eq!((plan.bytes, plan.files), (10, 1));
    let out = storage
        .clear_and_record(&fx.store, "blobs", "expendable", "person", |_| {})
        .unwrap();
    assert_eq!(out["bytes_freed"], 10);
    assert_eq!(
        fx.store.get_blob(&keep.digest).unwrap(),
        tamma_store::BlobLookup::Present(b"document".to_vec())
    );
    assert_eq!(fx.cleared_events()[0]["action"], "storage.clear.blobs");
}

#[test]
fn durable_data_has_no_clear_path() {
    let fx = Fixture::new();
    fx.write("providers/acct/home/h", 1);
    let storage = fx.storage();
    for (sec, r) in [
        ("event_store", "database"),
        ("blobs", "required"),
        ("blobs", "artifacts"),
        ("blobs", "designs"),
        ("checkpoints", "repo:x"),
        ("databases", "workflows"),
        ("provider_tools", "account:acct"),
        ("context_store", "live"),
    ] {
        let err = storage.plan(sec, r).unwrap_err();
        assert_eq!(err.code(), "STORAGE.NOT_CLEARABLE", "{sec}/{r}");
        assert!(storage
            .clear_and_record(&fx.store, sec, r, "person", |_| {})
            .is_err());
    }
    for (sec, r) in [
        ("nope", "x"),
        ("logs", "nope"),
        ("provider_tools", "nope"),
        ("provider_tools", "cache:nobody"),
        ("worktrees", "nope"),
        // No workspace in this fixture.
        ("worktrees", "worktree:wt-1"),
    ] {
        assert_eq!(
            storage.plan(sec, r).unwrap_err().code(),
            "STORAGE.UNKNOWN_TARGET"
        );
    }
    assert!(fx.cleared_events().is_empty());
    // No durable row offers a clear.
    for s in measure(&storage).sections {
        for r in s.rows.iter().filter(|r| r.durable) {
            assert!(r.clear_action.is_none(), "{}/{}", s.id, r.id);
        }
    }
    // And the event tables refuse deletes and updates at the database level.
    crate::ipc::record_event(
        &fx.store,
        "GIT.STEP.STARTED",
        serde_json::json!({}),
        &[("k", "v")],
    );
    let conn = rusqlite::Connection::open(fx.root.join("tamma.db")).unwrap();
    for sql in [
        "DELETE FROM dcb_events",
        "UPDATE dcb_events SET type = 'X.Y.Z'",
        "DELETE FROM dcb_event_tags",
    ] {
        let err = conn.execute(sql, []).unwrap_err().to_string();
        assert!(err.contains("append-only"), "{sql}: {err}");
    }
}

/// A repository with one commit and a workspace over `R/worktrees`.
fn with_repo(fx: &mut Fixture) -> PathBuf {
    let ws = Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(fx.root.join("worktrees")))
            .unwrap(),
    );
    let repo = fx.root.parent().unwrap().join("app");
    std::fs::create_dir(&repo).unwrap();
    let git = ws.git();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.invalid"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git.cmd(&repo).args(args).run().unwrap();
    }
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git.cmd(&repo).args(["add", "-A"]).run().unwrap();
    git.cmd(&repo)
        .args(["commit", "-q", "--no-verify", "-m", "base"])
        .run()
        .unwrap();
    fx.workspace = Some(ws);
    repo
}

fn worktree(fx: &Fixture, repo: &Path, run: &str) -> tamma_git::WorktreeRecord {
    fx.workspace
        .as_ref()
        .unwrap()
        .create(&tamma_git::CreateRequest {
            repo_path: repo.to_path_buf(),
            workflow_id: run.into(),
            base_ref: "refs/heads/main".into(),
            mode: tamma_git::CheckoutMode::default(),
            start_from_origin: false,
        })
        .unwrap()
}

#[test]
fn an_active_runs_worktree_is_kept_and_a_finished_ones_can_go() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    let live = worktree(&fx, &repo, "wf-live");
    let done = worktree(&fx, &repo, "wf-done");
    let dirty = worktree(&fx, &repo, "wf-dirty");
    std::fs::write(dirty.worktree_path.join("unsaved.txt"), "work\n").unwrap();
    fx.finish("wf-done");
    fx.finish("wf-dirty");
    let storage = fx.storage();

    let report = measure(&storage);
    let live_row = row(
        &report,
        "worktrees",
        &format!("worktree:{}", live.worktree_id),
    );
    assert_eq!(live_row.note, Some("run_active"));
    assert!(live_row.durable && live_row.clear_action.is_none());
    assert_eq!(live_row.group.as_deref(), Some("app"));
    assert!(live_row.bytes > 0);
    let done_row = row(
        &report,
        "worktrees",
        &format!("worktree:{}", done.worktree_id),
    );
    assert_eq!(done_row.note, Some("run_finished"));
    assert_eq!(done_row.clear_action, Some("storage.clear.worktree"));
    // The project's checkpoints are listed (kept: they back undo and resume).
    let cps = &section(&report, "checkpoints").rows;
    assert_eq!(cps.len(), 1);
    assert!(cps[0].durable);
    assert_eq!(cps[0].label.as_deref(), Some("app"));

    // The active run's worktree is refused, at preview and at clear.
    let live_id = format!("worktree:{}", live.worktree_id);
    assert_eq!(
        storage.plan("worktrees", &live_id).unwrap_err().code(),
        "STORAGE.ACTIVE"
    );
    assert_eq!(
        storage
            .clear_and_record(&fx.store, "worktrees", &live_id, "person", |_| {})
            .unwrap_err()
            .code(),
        "STORAGE.ACTIVE"
    );
    assert!(live.worktree_path.exists());

    // A finished one with uncommitted changes is refused by the workspace and kept.
    let dirty_id = format!("worktree:{}", dirty.worktree_id);
    assert_eq!(
        storage
            .clear_and_record(&fx.store, "worktrees", &dirty_id, "person", |_| {})
            .unwrap_err()
            .code(),
        "STORAGE.CLEAR_FAILED"
    );
    assert!(dirty.worktree_path.join("unsaved.txt").exists());

    // A finished, clean one goes, and only it.
    let done_id = format!("worktree:{}", done.worktree_id);
    let plan = storage.plan("worktrees", &done_id).unwrap();
    assert_eq!(plan.paths, [done.worktree_path.display().to_string()]);
    let out = storage
        .clear_and_record(&fx.store, "worktrees", &done_id, "person", |_| {})
        .unwrap();
    assert_eq!(out["items_removed"], 1);
    assert!(!done.worktree_path.exists());
    assert!(live.worktree_path.exists());
    let events = fx.cleared_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["action"], "storage.clear.worktree");
    assert_eq!(events[0]["kind"], "worktree");
    assert!(!events[0].to_string().contains(&done.worktree_id));
}

#[test]
fn a_deleted_projects_checkpoints_are_listed_without_a_size() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    let rec = worktree(&fx, &repo, "wf-1");
    // A row naming a worktree the workspace doesn't know is refused.
    assert_eq!(
        fx.storage()
            .plan("worktrees", "worktree:wt-unknown")
            .unwrap_err()
            .code(),
        "STORAGE.UNKNOWN_TARGET"
    );
    std::fs::remove_dir_all(repo.join(".git")).unwrap();
    let report = measure(&fx.storage());
    let cps = &section(&report, "checkpoints").rows;
    assert_eq!(cps[0].note, Some("size_unknown"));
    assert_eq!(cps[0].bytes, 0);
    assert!(rec.worktree_path.exists());
}
