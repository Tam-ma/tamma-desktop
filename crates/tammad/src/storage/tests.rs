//! Storage sizes on a temp state root, the background cache, every clear and its event, and
//! the durable data that has no clear path.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tamma_core::agent_pids::AgentPidRegistry;
use tamma_core::Seq;
use tamma_store::{EventQuery, Retention, Store};
use tamma_workflows::EndedRuns;

use super::*;

/// 64 KiB: on APFS, ext4 and NTFS a written file this size takes exactly this much.
const CHUNK: usize = 64 * 1024;

/// The person, clearing an action at level 3.
const PERSON: Allowed = Allowed {
    by: By::Person,
    level: Some(3),
};
/// The autonomy policy, with the level unread.
const POLICY: Allowed = Allowed {
    by: By::Policy,
    level: None,
};

type Ids = Arc<Mutex<HashSet<String>>>;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    finished: Ids,
    agents: AgentPidRegistry,
    workspace: Option<Arc<tamma_git::Workspace>>,
    /// Tracked projects' folders.
    projects: Arc<Mutex<Vec<PathBuf>>>,
    /// Package managers' global caches.
    packages: Arc<Mutex<Vec<caches::PackageCache>>>,
}

/// A hold that reads `ids` under its lock, as the workflows and threads services do.
fn hold(ids: &Ids) -> HoldFn {
    let ids = ids.clone();
    Arc::new(move |f: &mut dyn FnMut(&EndedRuns)| f(&ended(&ids.lock().unwrap())))
}

/// What the workflows service says of these runs: one named `…-failed` or `…-open` can go on,
/// and something still works for one named `…-busy`.
fn ended(ids: &HashSet<String>) -> EndedRuns {
    let named = |ends: &[&str]| -> HashSet<String> {
        let ids = ids.iter().filter(|id| ends.iter().any(|e| id.ends_with(e)));
        ids.cloned().collect()
    };
    EndedRuns {
        ended: ids.clone(),
        at_rest: ids.difference(&named(&["-busy"])).cloned().collect(),
        can_go_on: named(&["-failed", "-open"]),
    }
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
            agents: AgentPidRegistry::new(),
            workspace: None,
            projects: Arc::default(),
            packages: Arc::default(),
        }
    }

    fn locations(&self) -> Locations {
        let finished = self.finished.clone();
        let agents = self.agents.clone();
        let projects = self.projects.clone();
        let packages = self.packages.clone();
        Locations {
            root: self.root.clone(),
            store: self.store.clone(),
            workspace: self.workspace.clone(),
            runs: Arc::new(move || ended(&finished.lock().unwrap())),
            agents_busy: Arc::new(move || !agents.snapshot().is_empty()),
            projects: Arc::new(move || projects.lock().unwrap().clone()),
            package_caches: Arc::new(move || packages.lock().unwrap().clone()),
        }
    }

    /// The shipped sections, with launches that settle at once.
    fn storage(&self) -> Arc<Storage> {
        self.storage_settling(Duration::ZERO)
    }

    fn storage_settling(&self, launch_settle: Duration) -> Arc<Storage> {
        self.storage_with(Gates {
            hold_runs: hold(&self.finished),
            agents: self.agents.clone(),
            launch_settle,
        })
    }

    fn storage_with(&self, gates: Gates) -> Arc<Storage> {
        let storage = Arc::new(Storage::with_gates(gates));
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

    fn finish(&self, run: &str) {
        self.finished.lock().unwrap().insert(run.to_owned());
    }

    /// Records the person's clears of old logs in this fixture's store.
    fn act(&self) -> ClearAct {
        ClearAct::new(self.store.clone(), "storage.clear.logs", PERSON)
    }

    /// The `ACT.STORAGE.CLEARED` payloads recorded so far, oldest first.
    fn acts(&self) -> Vec<Value> {
        let page = self.store.read_page(&EventQuery::after(Seq::ZERO)).unwrap();
        page.events
            .into_iter()
            .filter(|e| e.event_type.as_str() == tamma_core::act_events::STORAGE_CLEARED)
            .map(|e| e.payload)
            .collect()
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

/// Previews `sec/r`, then clears what that preview listed.
fn clear(
    storage: &Arc<Storage>,
    store: &Store,
    sec: &str,
    r: &str,
    by: Allowed,
) -> Result<Value, ClearError> {
    let plan = storage.plan(sec, r)?;
    storage.clear_and_record(store, sec, r, &plan.token, by, |_| {})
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
    // A hard link is counted once, on every system.
    let a = fx.write("connectors/tmp/a", 1);
    std::fs::hard_link(&a, fx.path("connectors/tmp/b")).unwrap();
    fx.store
        .put_blob(&vec![1u8; 1000], Retention::Required)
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
            "evidence",
            "build_caches",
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
    let connector = row(&report, "scratch", "connector_temp");
    assert_eq!((connector.bytes, connector.files), (c, 1));
    // Nothing records who owns a connector's scratch: measured, never offered for clearing.
    assert_eq!(connector.note, Some("owner_unknown"));
    assert!(connector.clear_action.is_none());
    assert_eq!(row(&report, "evidence", "run_evidence").bytes, c);
    let threads = row(&report, "scratch", "thread_scratch");
    assert_eq!(threads.note, Some("thread_output"));
    assert!(threads.clear_action.is_none());
    assert_eq!(row(&report, "sandbox", "launchers").bytes, c);
    assert_eq!(row(&report, "provider_tools", "cache:acct").bytes, 2 * c);
    assert_eq!(row(&report, "provider_tools", "account:acct").bytes, c);
    assert_eq!(row(&report, "databases", "workflows").bytes, c);
    let attachments = row(&report, "blobs", "attachments");
    assert!(attachments.durable && attachments.clear_action.is_none());
    assert_eq!(attachments.files, 1);
    assert!(attachments.bytes >= 1000);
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
    let fx = Fixture::new();
    let act = fx.act();
    assert_eq!(
        walk::remove_item(dir.path(), &missing, &act).unwrap(),
        Usage::default()
    );
    assert_eq!(
        walk::empty_folder(dir.path(), &missing, &act).unwrap(),
        Usage::default()
    );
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

/// A section that panics while measuring.
#[derive(Debug)]
struct Panicking;

impl Section for Panicking {
    fn id(&self) -> &'static str {
        "context_store"
    }

    fn measure(&self, _cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        panic!("a measurement bug")
    }
}

#[test]
fn a_measurement_that_panics_is_still_marked_done() {
    let storage = Arc::new(Storage::default());
    storage.register(Arc::new(Panicking));
    let mut jobs: Jobs = Vec::new();
    storage.start(true, |j| jobs.push(j));
    let job = jobs.pop().unwrap();
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err());
    // Not stuck "measuring": the next read starts a new measurement.
    let next = storage.report(|j| jobs.push(j));
    assert_eq!(next["measuring"], true);
    assert_eq!(jobs.len(), 1);
}

/// A section with the given id and nothing to clear.
#[derive(Debug)]
struct KeptOnly(&'static str);

impl Section for KeptOnly {
    fn id(&self) -> &'static str {
        self.0
    }

    fn measure(&self, _cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        Ok(SectionReport::measured(self.0, Vec::new()))
    }
}

#[test]
fn a_clear_removes_only_what_its_preview_listed_and_uses_it_once() {
    let fx = Fixture::new();
    let old = fx.write("logs/tammad.jsonl.1", 1);
    let live = fx.write("logs/tammad.jsonl", 1);
    let storage = fx.storage();
    let plan = storage.plan("logs", "old_logs").unwrap();
    assert_eq!(plan.token.len(), 32);
    // A log rotated after the preview wasn't shown, so it stays.
    let newer = fx.write("logs/tammad.jsonl.2", 1);

    // Another row can't use the token, and a made-up one confirms nothing.
    for (r, token) in [("daemon_log", plan.token.as_str()), ("old_logs", "made-up")] {
        let err = storage
            .clear_and_record(&fx.store, "logs", r, token, PERSON, |_| {})
            .unwrap_err();
        assert_eq!(err.code(), "STORAGE.PREVIEW_EXPIRED", "{r}");
    }
    assert_eq!(
        storage.previewed_action("logs", "old_logs", &plan.token),
        Ok("storage.clear.logs")
    );
    let out = storage
        .clear_and_record(&fx.store, "logs", "old_logs", &plan.token, PERSON, |_| {})
        .unwrap();
    assert_eq!(out["items_removed"], 1);
    assert!(!old.exists());
    assert_kept(&[&newer, &live]);
    // Used once.
    let again = storage
        .clear_and_record(&fx.store, "logs", "old_logs", &plan.token, PERSON, |_| {})
        .unwrap_err();
    assert_eq!(again.code(), "STORAGE.PREVIEW_EXPIRED");

    // Only the latest previews are kept open.
    let first = storage.plan("logs", "old_logs").unwrap();
    for _ in 0..PREVIEWS_KEPT {
        storage.plan("logs", "old_logs").unwrap();
    }
    assert!(storage
        .previewed_action("logs", "old_logs", &first.token)
        .is_err());

    // A section replaced after the preview (another store registering) clears nothing.
    let plan = storage.plan("logs", "old_logs").unwrap();
    storage.register(Arc::new(KeptOnly("logs")));
    let err = storage
        .clear_and_record(&fx.store, "logs", "old_logs", &plan.token, PERSON, |_| {})
        .unwrap_err();
    assert_eq!(err.code(), "STORAGE.NOT_CLEARABLE");
    assert!(newer.exists());
    assert_eq!(fx.cleared_events().len(), 1);
}

/// Every path in `keep` still exists.
fn assert_kept(keep: &[&Path]) {
    for p in keep {
        assert!(p.exists(), "{} must be kept", p.display());
    }
}

#[test]
fn each_clear_removes_only_what_its_owner_lets_go_and_records_it() {
    let fx = Fixture::new();
    fx.finish("run-done");
    let live_log = fx.write("logs/tammad.jsonl", 1);
    let old_log = fx.write("logs/tammad.jsonl.1", 1);
    // No worktree record says whose these are, so they stay.
    let setup_log = fx.write("worktrees/setup-logs/wt-gone.log", 1);
    let wt_scratch = fx.write("worktrees/scratch/wt-gone/x", 1);
    let tmp_done = fx.write("workflows/runs/run-done/tmp/t", 1);
    let tmp_live = fx.write("workflows/runs/run-live/tmp/t", 1);
    let ev_done = fx.write("workflows/runs/run-done/evidence/e", 1);
    let ev_live = fx.write("workflows/runs/run-live/evidence/e", 1);
    let snap_done = fx.write("workflows/design-snapshots/run-done.0a1b/s", 1);
    let snap_live = fx.write("workflows/design-snapshots/run-live.0a1b/s", 1);
    let snap_odd = fx.write("workflows/design-snapshots/unnamed/s", 1);
    // What is left of a thread's scratch is its own output, kept on purpose.
    let thread_scratch = fx.write("threads/scratch/th-done/x", 1);
    let xcode = fx.write("native/xcode-logs/build.log", 1);
    let connector = fx.write("connectors/tmp/c", 1);
    let wt_tmp = fx.write("worktrees/.tmp/partial", 1);
    let launcher = fx.write("sandbox/launchers/l.json", 1);
    let self_test = fx.write("sandbox/self-test-abc/run", 1);
    let canary = fx.write("sandbox/canary", 1);
    let cache = fx.write("providers/acct/xdg/cache/c", 1);
    let tmp = fx.write("providers/acct/tmp/t", 1);
    let home = fx.write("providers/acct/home/sign-in", 1);
    let workflows_db = fx.write("workflows/workflows.sqlite", 1);
    let storage = fx.storage();
    let all: Vec<PathBuf> = vec![
        live_log.clone(),
        old_log.clone(),
        setup_log.clone(),
        wt_scratch.clone(),
        tmp_done.clone(),
        tmp_live.clone(),
        ev_done.clone(),
        ev_live.clone(),
        snap_done.clone(),
        snap_live.clone(),
        snap_odd.clone(),
        thread_scratch.clone(),
        xcode.clone(),
        connector.clone(),
        wt_tmp.clone(),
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
        ("logs", "setup_logs", vec![]),
        ("scratch", "run_temp", vec![&tmp_done]),
        ("scratch", "design_snapshots", vec![&snap_done]),
        ("scratch", "worktree_scratch", vec![]),
        ("evidence", "run_evidence", vec![&ev_done]),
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
            .clear_and_record(&fx.store, sec, r, &plan.token, PERSON, |_| {})
            .unwrap();
        assert_eq!(out["bytes_freed"], plan.bytes, "{sec}/{r}");
        gone.extend(removes.iter().map(|p| (*p).clone()));
        for p in &all {
            let should_exist = !gone.iter().any(|g| p == g);
            assert_eq!(p.exists(), should_exist, "{sec}/{r}: {}", p.display());
        }
    }
    // Rows whose owner no record names, and threads' kept output, are measured but never
    // cleared.
    for (sec, r) in [
        ("scratch", "thread_scratch"),
        ("logs", "xcode_logs"),
        ("scratch", "connector_temp"),
        ("scratch", "worktree_temp"),
        ("sandbox", "self_tests"),
    ] {
        assert_eq!(
            storage.plan(sec, r).unwrap_err().code(),
            "STORAGE.NOT_CLEARABLE",
            "{sec}/{r}"
        );
    }

    // The live service log is emptied in place, never removed.
    clear(&storage, &fx.store, "logs", "daemon_log", PERSON).unwrap();
    assert_eq!(std::fs::metadata(&live_log).unwrap().len(), 0);

    // Launch files and tool caches go only while no agent runs.
    let agent = fx.agents.register(4_000_001);
    assert!(storage
        .plan("sandbox", "launchers")
        .unwrap()
        .paths
        .is_empty());
    assert!(matches!(
        storage.plan("provider_tools", "cache:acct"),
        Err(ClearError::Active(_))
    ));
    drop(agent);

    // Checked again at the clear, with launches held: an agent that started after the
    // preview keeps its files.
    let launchers = storage.plan("sandbox", "launchers").unwrap();
    let caches = storage.plan("provider_tools", "cache:acct").unwrap();
    assert_eq!((launchers.paths.len(), caches.paths.len()), (1, 2));
    let agent = fx.agents.register(4_000_002);
    let out = storage
        .clear_and_record(
            &fx.store,
            "sandbox",
            "launchers",
            &launchers.token,
            PERSON,
            |_| {},
        )
        .unwrap();
    assert_eq!(out["items_removed"], 0);
    let err = storage
        .clear_and_record(
            &fx.store,
            "provider_tools",
            "cache:acct",
            &caches.token,
            PERSON,
            |_| {},
        )
        .unwrap_err();
    assert_eq!(err.code(), "STORAGE.ACTIVE");
    drop(agent);
    // So does one launched moments ago that hasn't registered its process yet.
    let settling = fx.storage_settling(Duration::from_secs(3600));
    let caches = settling.plan("provider_tools", "cache:acct").unwrap();
    fx.agents.ensure_sealed().unwrap();
    let err = settling
        .clear_and_record(
            &fx.store,
            "provider_tools",
            "cache:acct",
            &caches.token,
            PERSON,
            |_| {},
        )
        .unwrap_err();
    assert_eq!(err.code(), "STORAGE.ACTIVE");
    assert_kept(&[&launcher, &cache, &tmp]);

    clear(&storage, &fx.store, "sandbox", "launchers", PERSON).unwrap();
    assert!(!launcher.exists());
    let out = clear(&storage, &fx.store, "provider_tools", "cache:acct", POLICY).unwrap();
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
        &snap_odd,
        &thread_scratch,
        &setup_log,
        &wt_scratch,
        &xcode,
        &connector,
        &wt_tmp,
        &self_test,
    ]);

    // One act-only event per clear that ran (a refused one records nothing): the action and
    // counts, never a path.
    let events = fx.cleared_events();
    assert_eq!(events.len(), cases.len() + 4);
    let first = &events[0];
    assert_eq!(first["action"], "storage.clear.logs");
    assert_eq!(first["section"], "logs");
    assert_eq!(first["kind"], "old_logs");
    assert_eq!(first["bytes_freed"], CHUNK as u64);
    assert_eq!(first["items_removed"], 1);
    assert_eq!(first["items_failed"], 0);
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
            "storage.clear.evidence",
            "storage.clear.provider_cache",
        ])
    );

    // And each item every clear acted on is its own act event: what was done to which path
    // (relative to Tamma's folder), what that freed, and the action and decision behind it.
    let acts = fx.acts();
    // Relative names are written with `/` on every system.
    let shown = |rel: &str| rel.to_string();
    for a in &acts {
        let ty = tamma_core::act_events::STORAGE_CLEARED;
        assert!(
            tamma_core::act_events::missing_fields(ty, a).is_empty(),
            "{a}"
        );
        let mut body = a.as_object().unwrap().clone();
        assert!(
            tamma_core::act_events::sanitize(ty, &mut body).is_empty(),
            "{a}"
        );
        assert!(
            !a.to_string().contains(&root),
            "paths are shown relative: {a}"
        );
        assert_eq!(
            (&a["status"], &a["decidedBy"]),
            (&json!("ok"), &json!("tamma"))
        );
    }
    let first = &acts[0];
    assert_eq!(first["op"], "removed");
    assert_eq!(first["path"], shown("logs/tammad.jsonl.1"));
    assert_eq!(
        (&first["bytes"], &first["files"]),
        (&json!(CHUNK), &json!(1))
    );
    assert_eq!(first["actionId"], "storage.clear.logs");
    assert_eq!(
        (&first["decision"], &first["level"]),
        (&json!("asked"), &json!(3))
    );
    let truncated: Vec<&Value> = acts.iter().filter(|a| a["op"] == "truncated").collect();
    assert_eq!(truncated.len(), 1);
    assert_eq!(truncated[0]["path"], shown("logs/tammad.jsonl"));
    // The policy's clear of the tool caches: two folders emptied, its level unread.
    let emptied: Vec<&Value> = acts.iter().filter(|a| a["op"] == "emptied").collect();
    let paths: HashSet<&str> = emptied.iter().filter_map(|a| a["path"].as_str()).collect();
    let (cache_dir, tmp_dir) = (
        shown("providers/acct/xdg/cache"),
        shown("providers/acct/tmp"),
    );
    assert_eq!(paths, HashSet::from([cache_dir.as_str(), tmp_dir.as_str()]));
    for a in &emptied {
        assert_eq!(a["actionId"], "storage.clear.provider_cache");
        assert_eq!(
            (&a["decision"], &a["level"], &a["bytes"]),
            (&json!("auto"), &Value::Null, &json!(CHUNK))
        );
    }
    // Every clear that freed bytes is in the acts, to the byte.
    let summed: u64 = events
        .iter()
        .filter_map(|e| e["bytes_freed"].as_u64())
        .sum();
    let acted: u64 = acts.iter().filter_map(|a| a["bytes"].as_u64()).sum();
    assert_eq!(acted, summed);
}

/// A clear goes on past an item it can't remove and records what it did.
#[cfg(unix)]
#[test]
fn a_clear_that_partly_fails_still_records_what_it_freed() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    fx.finish("run-a");
    fx.finish("run-b");
    let a = fx.write("workflows/runs/run-a/evidence/e", 1);
    let b = fx.write("workflows/runs/run-b/evidence/locked/e", 1);
    // Next to what can't go, in the same folder: removed all the same.
    let beside = fx.write("workflows/runs/run-b/evidence/other", 1);
    let locked = fx.path("workflows/runs/run-b/evidence/locked");
    let lock =
        |mode| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode)).unwrap();
    let storage = fx.storage();

    lock(0o555);
    let out = clear(&storage, &fx.store, "evidence", "run_evidence", PERSON);
    lock(0o755);
    let out = out.unwrap();
    assert_eq!(out["items_removed"], 1);
    assert_eq!(out["items_failed"], 1);
    assert_eq!(out["errors"].as_array().unwrap().len(), 1);
    // What went from the folder that failed counts as freed.
    assert_eq!(out["bytes_freed"], 2 * CHUNK as u64);
    assert!(!a.exists() && !beside.exists());
    assert!(b.exists());

    // When nothing could go, the clear fails, and the event still says what happened.
    lock(0o555);
    let err = clear(&storage, &fx.store, "evidence", "run_evidence", PERSON);
    lock(0o755);
    assert_eq!(err.unwrap_err().code(), "STORAGE.CLEAR_FAILED");
    assert!(b.exists());

    let events = fx.cleared_events();
    assert_eq!(events.len(), 2);
    assert_eq!(
        (
            events[0]["items_removed"].as_u64(),
            events[0]["items_failed"].as_u64()
        ),
        (Some(1), Some(1))
    );
    assert_eq!(
        (
            events[1]["items_removed"].as_u64(),
            events[1]["items_failed"].as_u64()
        ),
        (Some(0), Some(1))
    );
    let root = fx.root.display().to_string();
    for e in &events {
        assert!(
            !e.to_string().contains(&root),
            "no paths or reasons in events: {e}"
        );
    }

    // Each item's act says whether it went whole, part way or not at all.
    let acts: Vec<(String, String, u64)> = fx
        .acts()
        .iter()
        .map(|a| {
            let s = |k: &str| a[k].as_str().unwrap().to_owned();
            (s("path"), s("status"), a["bytes"].as_u64().unwrap())
        })
        .collect();
    let run = |id: &str| {
        format!("workflows/runs/{id}/evidence")
            .split('/')
            .collect::<PathBuf>()
            .display()
            .to_string()
    };
    assert_eq!(
        acts,
        vec![
            (run("run-a"), "ok".to_owned(), CHUNK as u64),
            (run("run-b"), "partial".to_owned(), CHUNK as u64),
            (run("run-b"), "failed".to_owned(), 0),
        ]
    );
}

#[test]
fn an_expired_preview_confirms_nothing() {
    let fx = Fixture::new();
    let old = fx.write("logs/tammad.jsonl.1", 1);
    let storage = Arc::new(Storage {
        preview_ttl: Duration::ZERO,
        ..Storage::with_gates(Gates::default())
    });
    for s in shipped_sections(&fx.locations()) {
        storage.register(s);
    }
    let plan = storage.plan("logs", "old_logs").unwrap();
    assert_eq!(
        storage
            .previewed_action("logs", "old_logs", &plan.token)
            .unwrap_err()
            .code(),
        "STORAGE.PREVIEW_EXPIRED"
    );
    let err = storage
        .clear_and_record(&fx.store, "logs", "old_logs", &plan.token, PERSON, |_| {})
        .unwrap_err();
    assert_eq!(err.code(), "STORAGE.PREVIEW_EXPIRED");
    assert!(old.exists());
    assert!(fx.cleared_events().is_empty());
}

/// Gates that run `change` on the `n`th hold (counting from 0): something changes between
/// two items of one clear.
fn changing_on(fx: &Fixture, n: u64, change: impl Fn() + Send + Sync + 'static) -> Gates {
    let calls = AtomicU64::new(0);
    let finished = fx.finished.clone();
    Gates {
        hold_runs: Arc::new(move |f: &mut dyn FnMut(&EndedRuns)| {
            if calls.fetch_add(1, Ordering::SeqCst) == n {
                change();
            }
            f(&ended(&finished.lock().unwrap()))
        }),
        agents: fx.agents.clone(),
        launch_settle: Duration::ZERO,
    }
}

#[test]
fn each_item_is_checked_again_as_it_goes() {
    let fx = Fixture::new();
    fx.finish("run-a");
    fx.finish("run-b");
    let a = fx.write("workflows/runs/run-a/evidence/e", 1);
    let b = fx.write("workflows/runs/run-b/evidence/e", 1);
    // Run b is resumed while run a's evidence goes (the second hold sees it running).
    let finished = fx.finished.clone();
    let storage = fx.storage_with(changing_on(&fx, 1, move || {
        finished.lock().unwrap().remove("run-b");
    }));
    let out = clear(&storage, &fx.store, "evidence", "run_evidence", PERSON).unwrap();
    assert_eq!(
        (out["items_removed"].as_u64(), out["items_failed"].as_u64()),
        (Some(1), Some(0))
    );
    assert!(!a.exists());
    assert!(b.exists(), "a resumed run keeps its evidence");

    // An agent starts while the first cache folder is emptied: the second is kept.
    let cache = fx.write("providers/acct/xdg/cache/c", 1);
    let tmp = fx.write("providers/acct/tmp/t", 1);
    let started: Arc<Mutex<Vec<tamma_core::agent_pids::AgentPidGuard>>> = Arc::default();
    let (agents, keep) = (fx.agents.clone(), started.clone());
    let storage = fx.storage_with(changing_on(&fx, 1, move || {
        keep.lock().unwrap().push(agents.register(4_000_003));
    }));
    let out = clear(&storage, &fx.store, "provider_tools", "cache:acct", PERSON).unwrap();
    assert_eq!(
        (out["items_removed"].as_u64(), out["items_failed"].as_u64()),
        (Some(1), Some(1))
    );
    assert!(out["errors"][0]
        .as_str()
        .unwrap()
        .contains("an agent started"));
    assert!(!cache.exists());
    assert!(tmp.exists());
    drop(started);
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
        let err = clear(&storage, &fx.store, sec, r, PERSON).unwrap_err();
        assert!(matches!(err, ClearError::Failed(_)), "{sec}/{r}: {err:?}");
    }
    assert_eq!(std::fs::read(&precious).unwrap(), b"keep");
    assert_eq!(std::fs::read(&run_file).unwrap(), b"keep");
    // Each refused item is recorded as failed; nothing was freed.
    let events = fx.cleared_events();
    assert_eq!(events.len(), 3);
    for e in &events {
        assert_eq!(e["items_removed"], 0, "{e}");
        assert_eq!(e["items_failed"], 1, "{e}");
    }

    // A link that is itself an entry is never listed, so nothing goes through it.
    std::fs::remove_file(fx.path("logs/tammad.jsonl")).unwrap();
    symlink(&outside, fx.path("logs/old-link")).unwrap();
    assert!(storage.plan("logs", "old_logs").unwrap().paths.is_empty());
    assert!(std::fs::symlink_metadata(fx.path("logs/old-link")).is_ok());
}

#[test]
fn durable_data_has_no_clear_path() {
    let fx = Fixture::new();
    fx.write("providers/acct/home/h", 1);
    let storage = fx.storage();
    for (sec, r) in [
        ("event_store", "database"),
        ("blobs", "attachments"),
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
            .clear_and_record(&fx.store, sec, r, "any", PERSON, |_| {})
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
    // A worktree's setup log and scratch follow its run.
    let setup_done = fx.write(&format!("worktrees/setup-logs/{}.log", done.worktree_id), 1);
    let setup_live = fx.write(&format!("worktrees/setup-logs/{}.log", live.worktree_id), 1);
    let scratch_done = fx.write(&format!("worktrees/scratch/{}/x", done.worktree_id), 1);
    let scratch_live = fx.write(&format!("worktrees/scratch/{}/x", live.worktree_id), 1);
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
    // The project is listed under checkpoints (kept: they back undo and resume).
    let cps = &section(&report, "checkpoints").rows;
    assert_eq!(cps.len(), 1);
    assert!(cps[0].durable);
    assert_eq!(cps[0].label.as_deref(), Some("app"));

    // The active run's worktree is refused at preview.
    let live_id = format!("worktree:{}", live.worktree_id);
    assert_eq!(
        storage.plan("worktrees", &live_id).unwrap_err().code(),
        "STORAGE.ACTIVE"
    );
    // And at the clear, when its run is revived after the preview.
    let done_id = format!("worktree:{}", done.worktree_id);
    let plan = storage.plan("worktrees", &done_id).unwrap();
    assert_eq!(plan.paths, [done.worktree_path.display().to_string()]);
    fx.finished.lock().unwrap().remove("wf-done");
    assert_eq!(
        storage
            .clear_and_record(
                &fx.store,
                "worktrees",
                &done_id,
                &plan.token,
                PERSON,
                |_| {}
            )
            .unwrap_err()
            .code(),
        "STORAGE.ACTIVE"
    );
    assert!(done.worktree_path.exists());
    fx.finish("wf-done");

    // A finished run's setup log and scratch go; the active run's stay.
    for (r, done_path) in [
        ("setup_logs", &setup_done),
        ("worktree_scratch", &scratch_done),
    ] {
        let sec = if r == "setup_logs" { "logs" } else { "scratch" };
        let plan = storage.plan(sec, r).unwrap();
        assert_eq!(plan.paths.len(), 1, "{r}: {:?}", plan.paths);
        clear(&storage, &fx.store, sec, r, PERSON).unwrap();
        assert!(!done_path.exists(), "{r}");
    }
    assert_kept(&[&setup_live, &scratch_live]);

    // A finished one with uncommitted changes is kept, and the refusal says where it is.
    let dirty_id = format!("worktree:{}", dirty.worktree_id);
    let err = storage.plan("worktrees", &dirty_id).unwrap_err();
    assert_eq!(err.code(), "STORAGE.UNSAVED");
    assert!(err
        .message()
        .contains(&dirty.worktree_path.display().to_string()));
    assert!(dirty.worktree_path.join("unsaved.txt").exists());

    // A finished, clean one goes, and only it.
    let out = clear(&storage, &fx.store, "worktrees", &done_id, PERSON).unwrap();
    assert_eq!(out["items_removed"], 1);
    assert!(!done.worktree_path.exists());
    assert!(live.worktree_path.exists());
    let events = fx.cleared_events();
    assert_eq!(events.len(), 3);
    assert_eq!(events[2]["action"], "storage.clear.worktree");
    assert_eq!(events[2]["kind"], "worktree");
    for e in &events {
        assert!(!e.to_string().contains(&done.worktree_id), "{e}");
    }
    // The checkout it acted on, named by its path (relative to Tamma's folder when inside it)
    // with what it freed.
    let shown = |p: &Path| tamma_core::act_events::shown_path(&p.to_string_lossy(), Some(&fx.root));
    let worktree_acts: Vec<(Value, Value, bool)> = fx
        .acts()
        .into_iter()
        .filter(|a| a["actionId"] == "storage.clear.worktree")
        .map(|a| {
            (
                a["path"].clone(),
                a["status"].clone(),
                a["bytes"].as_u64().unwrap() > 0,
            )
        })
        .collect();
    assert_eq!(
        worktree_acts,
        vec![(json!(shown(&done.worktree_path)), json!("ok"), true),]
    );
}

/// The review's reproduction: a commit made inside a checkpointed turn lives only on the run
/// branch and the checkpoint. Clearing the worktree removes the checkout and nothing else.
#[test]
fn clearing_a_worktree_keeps_its_branch_and_checkpoints() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    let rec = worktree(&fx, &repo, "wf-cp");
    let ws = fx.workspace.clone().unwrap();
    let cp = ws
        .checkpoint_begin(&rec.worktree_id, "wf-cp", "turn-1")
        .unwrap();
    std::fs::write(rec.worktree_path.join("work.txt"), "not pushed\n").unwrap();
    let git = ws.git();
    git.cmd(&rec.worktree_path)
        .args(["add", "-A"])
        .run()
        .unwrap();
    git.cmd(&rec.worktree_path)
        .args(["commit", "-q", "--no-verify", "-m", "work"])
        .run()
        .unwrap();
    let commit = git
        .cmd(&rec.worktree_path)
        .args(["rev-parse", "HEAD"])
        .run()
        .unwrap()
        .text();
    ws.checkpoint_end(&cp.checkpoint_id).unwrap();
    assert_eq!(ws.checkpoints(&rec.worktree_id).len(), 1);
    fx.finish("wf-cp");

    let storage = fx.storage();
    let id = format!("worktree:{}", rec.worktree_id);
    let out = clear(&storage, &fx.store, "worktrees", &id, PERSON).unwrap();
    assert_eq!(out["items_removed"], 1);
    assert!(!rec.worktree_path.exists());

    let branch = rec.branch.clone().unwrap();
    let tip = git
        .cmd(&repo)
        .args(["rev-parse", "--verify", branch.as_str()])
        .run()
        .unwrap();
    assert!(tip.success(), "the run branch `{branch}` must survive");
    assert_eq!(tip.text(), commit);
    assert_eq!(ws.checkpoints(&rec.worktree_id).len(), 1);
}

/// A local `.env` is no change to Git, yet it goes with the checkout: the preview names it, and
/// one that came later needs a new preview.
#[test]
fn a_worktree_preview_names_the_ignored_files_that_go_too() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    std::fs::write(repo.join(".git/info/exclude"), ".env*\n").unwrap();
    let rec = worktree(&fx, &repo, "wf-env");
    fx.finish("wf-env");
    let storage = fx.storage();
    let id = format!("worktree:{}", rec.worktree_id);
    assert!(storage.plan("worktrees", &id).unwrap().ignored.is_empty());

    std::fs::write(rec.worktree_path.join(".env"), "KEY=\n").unwrap();
    let plan = storage.plan("worktrees", &id).unwrap();
    assert_eq!(plan.ignored, [".env"]);

    std::fs::write(rec.worktree_path.join(".env.local"), "KEY=\n").unwrap();
    let go =
        |token: &str| storage.clear_and_record(&fx.store, "worktrees", &id, token, PERSON, |_| {});
    assert_eq!(
        go(&plan.token).unwrap_err().code(),
        "STORAGE.PREVIEW_EXPIRED"
    );
    assert!(rec.worktree_path.exists());

    let plan = storage.plan("worktrees", &id).unwrap();
    assert_eq!(plan.ignored, [".env", ".env.local"]);
    go(&plan.token).unwrap();
    assert!(!rec.worktree_path.exists());
    // What an event says names no file.
    assert!(!json!(fx.cleared_events()).to_string().contains(".env"));
}

/// A worktree removal that fails after the checkout went (here the registry can't be saved
/// afterwards) still counts what it freed, in the summary and in the item's act.
#[cfg(unix)]
#[test]
fn a_worktree_removal_that_fails_late_still_counts_what_went() {
    use std::os::unix::fs::PermissionsExt;
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    let rec = worktree(&fx, &repo, "wf-late");
    fx.finish("wf-late");
    let storage = fx.storage();
    let id = format!("worktree:{}", rec.worktree_id);
    let plan = storage.plan("worktrees", &id).unwrap();
    assert!(plan.bytes > 0);
    // The checkout's own folder can still be removed; the registry beside it can't be rewritten.
    let registry_dir = fx.root.join("worktrees");
    let lock = |mode| {
        std::fs::set_permissions(&registry_dir, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    lock(0o555);
    let err = storage.clear_and_record(&fx.store, "worktrees", &id, &plan.token, PERSON, |_| {});
    lock(0o755);
    assert_eq!(err.unwrap_err().code(), "STORAGE.CLEAR_FAILED");
    assert!(
        !rec.worktree_path.exists(),
        "the checkout went before the failure"
    );

    let summary = &fx.cleared_events()[0];
    assert_eq!(
        (&summary["bytes_freed"], &summary["items_failed"]),
        (&json!(plan.bytes), &json!(1))
    );
    let acts = fx.acts();
    assert_eq!(acts.len(), 1);
    assert_eq!(
        (&acts[0]["status"], &acts[0]["bytes"], &acts[0]["files"]),
        (&json!("partial"), &json!(plan.bytes), &json!(plan.files))
    );
}

/// A commit made on a detached HEAD is held by no branch or checkpoint: removing the checkout
/// would lose it, so the clear refuses until something holds it.
#[test]
fn a_commit_only_the_checkout_holds_keeps_the_checkout() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    let rec = worktree(&fx, &repo, "wf-detached");
    let ws = fx.workspace.clone().unwrap();
    let git = ws.git();
    let at = &rec.worktree_path;
    git.cmd(at)
        .args(["switch", "-q", "--detach"])
        .run()
        .unwrap();
    std::fs::write(at.join("loose.txt"), "only here\n").unwrap();
    git.cmd(at).args(["add", "-A"]).run().unwrap();
    git.cmd(at)
        .args(["commit", "-q", "--no-verify", "-m", "loose"])
        .run()
        .unwrap();
    let commit = git
        .cmd(at)
        .args(["rev-parse", "HEAD"])
        .run()
        .unwrap()
        .text();
    fx.finish("wf-detached");
    let storage = fx.storage();
    let id = format!("worktree:{}", rec.worktree_id);

    let err = clear(&storage, &fx.store, "worktrees", &id, PERSON).unwrap_err();
    assert_eq!(err.code(), "STORAGE.UNSAVED");
    assert!(
        err.message().contains("on no branch or checkpoint"),
        "{err:?}"
    );
    assert!(at.join("loose.txt").exists());

    // Once a branch holds the commit, the checkout may go, and the commit stays.
    git.cmd(at).args(["branch", "keep-loose"]).run().unwrap();
    clear(&storage, &fx.store, "worktrees", &id, PERSON).unwrap();
    assert!(!at.exists());
    let kept = git
        .cmd(&repo)
        .args(["rev-parse", "--verify", "keep-loose"])
        .run()
        .unwrap()
        .text();
    assert_eq!(kept, commit);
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

#[path = "caches_tests.rs"]
mod caches_tests;

/// Nothing in a preview may stay unnamed: a worktree that can't be read gets none, and one that
/// can't be read any more keeps what it holds.
#[test]
fn a_worktree_that_cannot_be_read_is_kept() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    std::fs::write(repo.join(".git/info/exclude"), ".env\nnode_modules\n").unwrap();
    std::fs::write(repo.join("package.json"), "{}\n").unwrap();
    let rec = worktree(&fx, &repo, "wf-odd");
    fx.finish("wf-odd");
    let at = &rec.worktree_path;
    std::fs::write(at.join(".env"), "KEY=\n").unwrap();
    let storage = fx.storage();
    let id = format!("worktree:{}", rec.worktree_id);
    let plan = storage.plan("worktrees", &id).unwrap();

    let ws = fx.workspace.clone().unwrap();
    let own = ws
        .git()
        .cmd(at)
        .args(["rev-parse", "--absolute-git-dir"])
        .run()
        .unwrap()
        .text();
    std::fs::write(Path::new(&own).join("index"), "broken").unwrap();
    let go = storage.clear_and_record(&fx.store, "worktrees", &id, &plan.token, PERSON, |_| {});
    for err in [go.unwrap_err(), storage.plan("worktrees", &id).unwrap_err()] {
        assert_eq!(err.code(), "STORAGE.UNREADABLE");
        assert!(err.message().contains(&at.display().to_string()));
    }
    assert!(at.join(".env").exists());
}

/// The preview named `.env`; what is in it changed since.
#[test]
fn an_edit_after_the_preview_needs_a_new_one() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    std::fs::write(repo.join(".git/info/exclude"), "*.log\n.env\n").unwrap();
    let rec = worktree(&fx, &repo, "wf-edit");
    fx.finish("wf-edit");
    let storage = fx.storage();
    let id = format!("worktree:{}", rec.worktree_id);
    std::fs::write(rec.worktree_path.join(".env"), "KEY=\n").unwrap();
    for n in 0..120 {
        std::fs::write(rec.worktree_path.join(format!("{n}.log")), "x").unwrap();
    }
    let plan = storage.plan("worktrees", &id).unwrap();
    assert_eq!((plan.ignored.len(), plan.ignored_total), (100, 121));
    std::fs::write(rec.worktree_path.join(".env"), "KEY=longer\n").unwrap();
    let go = storage.clear_and_record(&fx.store, "worktrees", &id, &plan.token, PERSON, |_| {});
    assert_eq!(go.unwrap_err().code(), "STORAGE.PREVIEW_EXPIRED");
    assert!(rec.worktree_path.join(".env").exists());
}

/// Git shows no change in a file it was told to skip, and doesn't look into build output.
#[test]
fn unsaved_work_git_does_not_show_keeps_the_worktree() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    std::fs::write(repo.join("kept.txt"), "one\n").unwrap();
    let ws = fx.workspace.clone().unwrap();
    let git = |at: &Path, args: &[&str]| ws.git().cmd(at).args(args).run().unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "kept"]);
    let rec = worktree(&fx, &repo, "wf-skip");
    fx.finish("wf-skip");
    let at = &rec.worktree_path;
    git(at, &["update-index", "--assume-unchanged", "kept.txt"]);
    std::fs::write(at.join("kept.txt"), "two\n").unwrap();
    let storage = fx.storage();
    let id = format!("worktree:{}", rec.worktree_id);
    let err = clear(&storage, &fx.store, "worktrees", &id, PERSON).unwrap_err();
    assert_eq!(err.code(), "STORAGE.UNSAVED");
    assert_eq!(
        std::fs::read_to_string(at.join("kept.txt")).unwrap(),
        "two\n"
    );
}

/// A run that failed, or that its last check left open, holds nothing back once its working
/// copy has nothing unsaved: the person clears it, and its branch stays.
#[test]
fn an_ended_runs_clean_copy_can_go_although_it_did_not_finish() {
    for run in ["wf-failed", "wf-open"] {
        let mut fx = Fixture::new();
        let repo = with_repo(&mut fx);
        let rec = worktree(&fx, &repo, run);
        fx.finish(run);
        let storage = fx.storage();
        let id = format!("worktree:{}", rec.worktree_id);
        let report = measure(&storage);
        let shown = row(&report, "worktrees", &id);
        assert_eq!(shown.note, Some("run_unfinished"));
        assert_eq!(shown.clear_action, Some("storage.clear.worktree"));
        assert_eq!(
            storage.plan("worktrees", &id).unwrap().note,
            Some("run_unfinished")
        );
        clear(&storage, &fx.store, "worktrees", &id, PERSON).unwrap();
        assert!(!rec.worktree_path.exists());
        let ws = fx.workspace.clone().unwrap();
        ws.git()
            .cmd(&repo)
            .args(["rev-parse", "--verify", rec.branch.as_deref().unwrap()])
            .run()
            .unwrap();
    }
}

#[test]
fn an_ended_runs_copy_with_unsaved_work_stays() {
    for run in ["wf-failed", "wf-open"] {
        let mut fx = Fixture::new();
        let repo = with_repo(&mut fx);
        let rec = worktree(&fx, &repo, run);
        std::fs::write(rec.worktree_path.join("draft.txt"), "draft\n").unwrap();
        fx.finish(run);
        let id = format!("worktree:{}", rec.worktree_id);
        let err = fx.storage().plan("worktrees", &id).unwrap_err();
        assert_eq!(err.code(), "STORAGE.UNSAVED");
        assert!(err.message().contains("has unsaved work, so it stays"));
        assert!(err
            .message()
            .contains(&rec.worktree_path.display().to_string()));
        assert!(rec.worktree_path.join("draft.txt").exists());
    }
}

/// `wf-live` runs, waits or was stopped by quitting; a coding run still works for `wf-busy`.
#[test]
fn a_copy_something_still_works_in_stays() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    let copies = [
        worktree(&fx, &repo, "wf-live"),
        worktree(&fx, &repo, "wf-busy"),
    ];
    fx.finish("wf-busy");
    let storage = fx.storage();
    for rec in copies {
        let id = format!("worktree:{}", rec.worktree_id);
        let report = measure(&storage);
        assert_eq!(row(&report, "worktrees", &id).note, Some("run_active"));
        let err = storage.plan("worktrees", &id).unwrap_err();
        assert_eq!(err.code(), "STORAGE.ACTIVE");
        assert!(rec.worktree_path.exists());
    }
}

/// Logs, scratch files and evidence hold no work: they can go once the run ended, however.
#[test]
fn a_failed_runs_logs_and_scratch_files_can_go() {
    let mut fx = Fixture::new();
    let repo = with_repo(&mut fx);
    let rec = worktree(&fx, &repo, "wf-failed");
    fx.finish("wf-failed");
    let kept = [
        (
            "logs",
            "setup_logs",
            format!("worktrees/setup-logs/{}.log", rec.worktree_id),
        ),
        (
            "scratch",
            "worktree_scratch",
            format!("worktrees/scratch/{}/x", rec.worktree_id),
        ),
        (
            "evidence",
            "run_evidence",
            "workflows/runs/wf-failed/evidence/e".into(),
        ),
    ];
    let storage = fx.storage();
    for (section, row, rel) in kept {
        let at = fx.write(&rel, 1);
        clear(&storage, &fx.store, section, row, PERSON).unwrap();
        assert!(!at.exists(), "{rel}");
    }
    assert!(rec.worktree_path.exists());
}
