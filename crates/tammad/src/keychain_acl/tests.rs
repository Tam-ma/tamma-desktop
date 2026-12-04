use super::*;
use std::path::PathBuf;
use std::process::Command;

const SERVICE: &str = "app.tamma.desktop.test-acl";
const FAKE: &[u8] = b"fake-value-for-the-acl-test";

fn app(path: &str) -> TrustedApp {
    TrustedApp {
        path: path.to_owned(),
        requirement: None,
    }
}

const TAMMAD: &str = "/Applications/Tamma.app/Contents/MacOS/tammad";
const REQ: &str = "identifier \"app.tamma.tammad\" and anchor apple generic and certificate \
                   1[field.1.2.840.113635.100.6.2.6] /* exists */ and certificate \
                   leaf[field.1.2.840.113635.100.6.1.13] /* exists */ and certificate \
                   leaf[subject.OU] = ABCDE12345";

fn me() -> Identity {
    Identity {
        paths: [TAMMAD.to_owned()].into(),
        requirements: [REQ.to_owned()].into(),
    }
}

#[test]
fn only_tamma_is_trusted_everything_else_is_exposed() {
    let me = me();
    let clean = ItemAccess {
        entries: vec![Some(vec![app(TAMMAD)]), Some(Vec::new())],
        partitions: vec!["teamid:ABCDE12345".into()],
    };
    assert_eq!(clean.exposure(&me), None);
    assert_eq!(ItemAccess::default().exposure(&me), None);

    for (other, why) in [
        (SECURITY_TOOL, "the security tool"),
        ("/usr/bin/python3", "another program"),
        (
            "/Applications/Other.app/Contents/MacOS/Other",
            "another program",
        ),
        (
            "/repo/target/debug/deps/d12_8-0123456789abcdef",
            "another program",
        ),
        ("", "another program"),
    ] {
        let mut item = clean.clone();
        item.entries = vec![Some(vec![app(TAMMAD), app(other)])];
        assert_eq!(item.exposure(&me), Some(why), "{other}");
    }

    let mut anyone = clean.clone();
    anyone.entries.push(None);
    assert_eq!(anyone.exposure(&me), Some("any program"));

    for partition in ["apple-tool:", "apple:"] {
        let mut item = clean.clone();
        item.partitions.push(partition.into());
        assert_eq!(
            item.exposure(&me),
            Some("an Apple partition"),
            "{partition}"
        );
    }
}

#[test]
fn only_tammas_exact_designated_requirement_counts_at_another_path() {
    let me = me();
    // The CLI's `tamma`, or Tamma moved or updated: another path, our exact requirement.
    let moved = TrustedApp {
        path: "/opt/elsewhere/TammaDesktop.app/Contents/MacOS/tamma".into(),
        requirement: Some(REQ.into()),
    };
    assert!(me.owns(&moved));
    let item = ItemAccess {
        entries: vec![Some(vec![app(TAMMAD), moved.clone()])],
        partitions: Vec::new(),
    };
    assert_eq!(item.exposure(&me), None);

    // Anything but our exact text is another program, however close.
    for requirement in [
        // Every Apple-signed program except Tamma.
        "anchor apple generic and !(certificate leaf[subject.OU] = ABCDE12345)".to_owned(),
        "anchor apple generic and not certificate leaf[subject.OU] = ABCDE12345".to_owned(),
        // Our OU clause inside a quoted string.
        "anchor apple generic and certificate leaf[subject.CN] = \"certificate leaf[subject.OU] = ABCDE12345\"".to_owned(),
        format!("{REQ} or identifier \"evil\""),
        format!("({REQ}) or anchor apple generic"),
        REQ.replace("ABCDE12345", "ZZZZZ99999"),
        format!("{REQ} and info[CFBundleVersion] = \"1\""),
        REQ.replace("identifier \"app.tamma.tammad\"", "identifier \"evil\""),
        format!(" {REQ}"),
        "cdhash H\"0123\"".to_owned(),
        String::new(),
    ] {
        let other = TrustedApp {
            path: "/opt/elsewhere/tool".into(),
            requirement: Some(requirement.clone()),
        };
        assert!(!me.owns(&other), "{requirement}");
    }
    let unsigned = Identity {
        requirements: BTreeSet::new(),
        ..me.clone()
    };
    assert!(!unsigned.owns(&moved));
    let tool = TrustedApp {
        path: SECURITY_TOOL.into(),
        requirement: Some(REQ.into()),
    };
    assert!(!me.owns(&tool));
}

#[test]
fn a_signed_programs_designated_requirement_is_read_as_text() {
    let url = CFURL::from_path("/bin/ls", false).unwrap();
    let code = SecStaticCode::from_path(&url, Flags::NONE).unwrap();
    let text = designated_requirement(code.as_CFTypeRef()).expect("requirement");
    assert!(
        text.contains("com.apple.ls") && text.contains("anchor apple"),
        "{text}"
    );
}

#[test]
fn this_program_and_the_tamma_programs_beside_it_are_tamma() {
    let own = own_identity();
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    for path in [exe.clone(), dir.join("tammad"), dir.join("tamma")] {
        assert!(
            own.owns(&app(&path.to_string_lossy())),
            "{}",
            path.display()
        );
    }
    assert!(!own.owns(&app(&dir.join("tamma-jev-eval").to_string_lossy())));
    // Ad-hoc test builds match by path only: no code-hash requirement is taken as ours.
    assert!(own.requirements.iter().all(|r| !r.starts_with("cdhash ")));
}

#[test]
fn partitions_are_read_from_the_hex_encoded_property_list() {
    let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>Partitions</key><array><string>apple-tool:</string><string>cdhash:abc</string></array></dict></plist>"#;
    assert_eq!(
        partitions_from_description(&hex::encode_upper(plist)),
        vec!["apple-tool:".to_owned(), "cdhash:abc".to_owned()]
    );
    assert!(partitions_from_description("app.tamma.desktop.jev").is_empty());
    assert_eq!(
        partitions_from_description("partitions apple-tool:,teamid:X"),
        vec!["apple-tool:".to_owned()]
    );
}

/// One test for the process-wide gate, so its steps never overlap.
#[test]
fn the_start_up_gate_holds_reads_while_a_check_runs_and_never_hangs() {
    let short = Duration::from_millis(200);
    assert_eq!(wait_ready(short), Ok(()));

    // A read during start waits for the check and then goes ahead: the hold exists only with
    // the thread that releases it.
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (read_after, after) = std::sync::mpsc::channel();
    spawn_check(
        move || {
            let _ = wait.recv_timeout(Duration::from_secs(5));
        },
        // What runs after the check (the key load) reads without waiting on itself.
        move || read_after.send(wait_ready(Duration::from_secs(5))).unwrap(),
    )
    .unwrap();
    let reader = std::thread::spawn(|| wait_ready(WAIT_LIMIT));
    std::thread::sleep(Duration::from_millis(100));
    assert!(!reader.is_finished(), "the read waits for the check");
    go.send(()).unwrap();
    assert_eq!(reader.join().unwrap(), Ok(()));
    assert_eq!(after.recv_timeout(Duration::from_secs(5)).unwrap(), Ok(()));

    // Two checks: reads wait for both.
    let (go1, wait1) = std::sync::mpsc::channel::<()>();
    let (go2, wait2) = std::sync::mpsc::channel::<()>();
    spawn_check(
        move || {
            let _ = wait1.recv_timeout(Duration::from_secs(5));
        },
        || (),
    )
    .unwrap();
    spawn_check(
        move || {
            let _ = wait2.recv_timeout(Duration::from_secs(5));
        },
        || (),
    )
    .unwrap();
    go1.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(wait_ready(Duration::from_millis(50)), Err(NotReady));

    // A prompt left open: the wait gives up at its limit, and at once on shutdown.
    let started = Instant::now();
    assert_eq!(wait_ready(short), Err(NotReady));
    assert!(started.elapsed() < Duration::from_secs(2));
    let waiter = std::thread::spawn(|| wait_ready(WAIT_LIMIT));
    std::thread::sleep(Duration::from_millis(50));
    release_waiters();
    assert_eq!(waiter.join().unwrap(), Err(NotReady));

    go2.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(wait_ready(short), Ok(()));

    // A check that panics still releases its hold.
    spawn_check(|| panic!("check failed"), || ()).unwrap();
    assert_eq!(wait_ready(Duration::from_secs(5)), Ok(()));
}

// -- An in-memory store ---------------------------------------------------------------------

/// `(service, account)` → value and access list.
type FakeItems = BTreeMap<(String, String), (Vec<u8>, ItemAccess)>;

/// In-memory keychain. Items it adds are exposed when `exposed_adds` is set, so every save
/// replaces. Each step yields, to shake out interleavings.
#[derive(Default)]
struct Fake {
    items: Mutex<FakeItems>,
    exposed_adds: bool,
    removed: Mutex<Vec<String>>,
    fail_remove: Option<String>,
}

const NOT_FOUND: OSStatus = errSecItemNotFound;

impl Store for Fake {
    type Item = (String, String);

    fn find(&self, service: &str, account: &str) -> Result<Option<Self::Item>, OSStatus> {
        std::thread::yield_now();
        let key = (service.to_owned(), account.to_owned());
        Ok(self.items.lock().unwrap().contains_key(&key).then_some(key))
    }

    fn access(&self, item: &Self::Item) -> Result<ItemAccess, OSStatus> {
        let items = self.items.lock().unwrap();
        items.get(item).map(|(_, a)| a.clone()).ok_or(NOT_FOUND)
    }

    fn read(&self, item: &Self::Item) -> Result<Zeroizing<Vec<u8>>, OSStatus> {
        std::thread::yield_now();
        let items = self.items.lock().unwrap();
        items
            .get(item)
            .map(|(v, _)| Zeroizing::new(v.clone()))
            .ok_or(NOT_FOUND)
    }

    fn add(&self, service: &str, account: &str, value: &[u8]) -> Result<(), OSStatus> {
        std::thread::yield_now();
        let mut items = self.items.lock().unwrap();
        let key = (service.to_owned(), account.to_owned());
        if items.contains_key(&key) {
            return Err(DUPLICATE_ITEM);
        }
        let access = ItemAccess {
            entries: if self.exposed_adds {
                vec![None]
            } else {
                Vec::new()
            },
            partitions: Vec::new(),
        };
        items.insert(key, (value.to_vec(), access));
        Ok(())
    }

    fn update(&self, item: &mut Self::Item, value: &[u8]) -> Result<(), OSStatus> {
        let mut items = self.items.lock().unwrap();
        let (v, _) = items.get_mut(item).ok_or(NOT_FOUND)?;
        *v = value.to_vec();
        Ok(())
    }

    fn remove(&self, item: &Self::Item) -> Result<(), OSStatus> {
        std::thread::yield_now();
        if self.fail_remove.as_deref() == Some(item.1.as_str()) {
            return Err(-1);
        }
        self.removed.lock().unwrap().push(item.1.clone());
        self.items
            .lock()
            .unwrap()
            .remove(item)
            .map(drop)
            .ok_or(NOT_FOUND)
    }

    fn accounts(&self, service: &str) -> Result<BTreeSet<String>, OSStatus> {
        let items = self.items.lock().unwrap();
        Ok(items
            .keys()
            .filter(|(s, _)| s == service)
            .map(|(_, a)| a.clone())
            .collect())
    }

    fn without_prompts<R>(&self, f: impl FnOnce() -> R) -> Result<R, OSStatus> {
        Ok(f())
    }
}

#[test]
fn concurrent_reads_never_take_the_copy_out_from_under_a_save() {
    let store = Arc::new(Fake {
        exposed_adds: true,
        ..Fake::default()
    });
    let account = "concurrent";
    store.add(SERVICE, account, b"v0").unwrap();
    let own = Identity::default();
    let mut threads = Vec::new();
    for writer in 0..4 {
        let (store, own) = (store.clone(), own.clone());
        threads.push(std::thread::spawn(move || {
            for n in 0..50 {
                let value = format!("w{writer}-{n}");
                assert_eq!(
                    save(&*store, SERVICE, account, value.as_bytes(), &own),
                    Ok(()),
                    "save {value}"
                );
            }
        }));
    }
    for _ in 0..4 {
        let store = store.clone();
        threads.push(std::thread::spawn(move || {
            for _ in 0..200 {
                let got = get(&*store, SERVICE, account).expect("read");
                assert!(got.is_some(), "the value is never missing");
            }
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
    let items = store.items.lock().unwrap();
    assert!(items.contains_key(&(SERVICE.to_owned(), account.to_owned())));
    assert!(!items.contains_key(&(SERVICE.to_owned(), staging(account))));
}

#[test]
fn a_delete_removes_the_copy_first_so_a_deleted_value_never_comes_back() {
    let store = Fake::default();
    store.add(SERVICE, "gone", FAKE).unwrap();
    store.add(SERVICE, &staging("gone"), FAKE).unwrap();
    delete(&store, SERVICE, "gone").unwrap();
    assert_eq!(
        *store.removed.lock().unwrap(),
        vec![staging("gone"), "gone".to_owned()]
    );
    assert_eq!(get(&store, SERVICE, "gone"), Ok(None));

    // Stopped between the two steps: the value is still there (not deleted), and no copy
    // remains to restore it after a later delete.
    let stuck = Fake {
        fail_remove: Some("kept".into()),
        ..Fake::default()
    };
    stuck.add(SERVICE, "kept", FAKE).unwrap();
    stuck.add(SERVICE, &staging("kept"), FAKE).unwrap();
    assert_eq!(delete(&stuck, SERVICE, "kept"), Err(Failure::Delete(-1)));
    assert!(stuck.find(SERVICE, &staging("kept")).unwrap().is_none());
}

#[test]
fn the_sweep_folds_copies_into_their_account_and_skips_missing_items() {
    let store = Fake::default();
    store.add(SERVICE, &staging("scope/a/n/K/1"), FAKE).unwrap();
    store.add(SERVICE, "other/a/n/K/1", FAKE).unwrap();
    let plan = Plan {
        jev: Some((SERVICE, true)),
        env: Some((SERVICE, false)),
    };
    let swept = sweep(&store, "scope", plan, &Identity::default());
    assert_eq!(swept, vec![(SERVICE.to_owned(), Ok(Outcome::Clean))]);
    assert_eq!(
        get(&store, SERVICE, "scope/a/n/K/1")
            .unwrap()
            .as_deref()
            .map(|v| &v[..]),
        Some(FAKE)
    );
}

// -- A temporary keychain -------------------------------------------------------------------

/// A keychain in a temporary folder with a random password, deleted on drop. Never the
/// person's login keychain.
struct TempKeychain {
    _dir: tempfile::TempDir,
    path: PathBuf,
    keychain: SecKeychain,
}

/// Set to `1` (macOS CI sets it) to fail, rather than not run, the tests that need a
/// temporary keychain when this machine cannot make one.
const REQUIRE_TEMP_KEYCHAIN_ENV: &str = "TAMMA_REQUIRE_TEMP_KEYCHAIN";

impl TempKeychain {
    fn new() -> Result<Self, String> {
        let dir = tempfile::tempdir().map_err(|e| format!("no temporary folder: {e}"))?;
        let path = dir.path().join("tamma-acl-test.keychain-db");
        let password = uuid::Uuid::new_v4().simple().to_string();
        let name = path
            .to_str()
            .ok_or("temporary path is not UTF-8")?
            .to_owned();
        if !security(&["create-keychain", "-p", &password, &name]) {
            return Err("`security create-keychain` failed".into());
        }
        // From here on the keychain exists: it is deleted again if it cannot be used.
        let opened = SecKeychain::open(&path)
            .map_err(|e| format!("the temporary keychain did not open: {e}"))
            .and_then(|mut keychain| {
                keychain
                    .unlock(Some(&password))
                    .map_err(|e| format!("the temporary keychain did not unlock: {e}"))?;
                Ok(keychain)
            });
        match opened {
            Ok(keychain) => Ok(Self {
                _dir: dir,
                path,
                keychain,
            }),
            Err(why) => {
                security(&["delete-keychain", &name]);
                Err(why)
            }
        }
    }

    /// A temporary keychain for a test, or `None` when this machine cannot make one and
    /// [`REQUIRE_TEMP_KEYCHAIN_ENV`] is not set (the test then says it did not run). With it
    /// set, that is a failure.
    fn for_test() -> Option<Self> {
        match Self::new() {
            Ok(kc) => Some(kc),
            Err(why) if std::env::var(REQUIRE_TEMP_KEYCHAIN_ENV).as_deref() == Ok("1") => {
                panic!("no temporary keychain: {why}")
            }
            Err(why) => {
                eprintln!(
                    "NOT RUN: no temporary keychain ({why}); set {REQUIRE_TEMP_KEYCHAIN_ENV}=1 \
                     to make this a failure"
                );
                None
            }
        }
    }

    fn path(&self) -> &str {
        self.path.to_str().unwrap_or_default()
    }

    fn exposure(&self, account: &str) -> Option<&'static str> {
        let item = self.keychain.find(SERVICE, account).unwrap().expect("item");
        self.keychain
            .access(&item)
            .unwrap()
            .exposure(&own_identity())
    }

    fn value(&self, account: &str) -> Option<Vec<u8>> {
        let item = self.keychain.find(SERVICE, account).unwrap()?;
        Some(self.keychain.read(&item).unwrap().to_vec())
    }

    fn exists(&self, account: &str) -> bool {
        self.keychain.find(SERVICE, account).unwrap().is_some()
    }

    /// Writes an item the way a script would, trusting `trusted` and this test program (so the
    /// test reads it without a prompt).
    fn add_with_security_tool(&self, account: &str, value: &[u8], trusted: &str) {
        let exe = std::env::current_exe().unwrap();
        assert!(security(&[
            "add-generic-password",
            "-s",
            SERVICE,
            "-a",
            account,
            "-w",
            std::str::from_utf8(value).unwrap(),
            "-T",
            trusted,
            "-T",
            exe.to_str().unwrap(),
            self.path(),
        ]));
    }
}

impl Drop for TempKeychain {
    fn drop(&mut self) {
        let path = self.path().to_owned();
        security(&["delete-keychain", &path]);
    }
}

fn security(args: &[&str]) -> bool {
    Command::new(SECURITY_TOOL)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn exposed_items_in_a_temporary_keychain_are_replaced_and_never_lost() {
    let Some(kc) = TempKeychain::for_test() else {
        return;
    };
    // A read that would need a prompt fails instead, so the test never waits on a dialog.
    let _no_prompts = SecKeychain::disable_user_interaction().unwrap();
    let k = &kc.keychain;
    let own = own_identity();

    // Added through the Security framework: only this program. Left alone, every time.
    k.add(SERVICE, "framework", FAKE).unwrap();
    assert_eq!(kc.exposure("framework"), None);
    assert_eq!(migrate(k, SERVICE, "framework", &own), Ok(Outcome::Clean));
    assert_eq!(migrate(k, SERVICE, "absent", &own), Ok(Outcome::Missing));

    // Trusting the `security` tool, or any other program: replaced, same value, no copy.
    for (account, other, why) in [
        ("tool", SECURITY_TOOL, "the security tool"),
        ("other", "/bin/ls", "another program"),
    ] {
        kc.add_with_security_tool(account, FAKE, other);
        assert_eq!(kc.exposure(account), Some(why));
        assert_eq!(migrate(k, SERVICE, account, &own), Ok(Outcome::Resaved));
        assert_eq!(kc.exposure(account), None);
        assert_eq!(kc.value(account).as_deref(), Some(FAKE));
        assert!(!kc.exists(&staging(account)));
        assert_eq!(migrate(k, SERVICE, account, &own), Ok(Outcome::Clean));
    }

    // A crash after the old item was deleted: the copy is restored on the next read.
    k.add(SERVICE, &staging("crashed"), FAKE).unwrap();
    assert_eq!(
        get(k, SERVICE, "crashed")
            .unwrap()
            .as_deref()
            .map(|v| &v[..]),
        Some(FAKE)
    );
    assert!(!kc.exists(&staging("crashed")));
    // A crash before that: the item is still there; the copy is just dropped.
    k.add(SERVICE, &staging("framework"), b"stale").unwrap();
    assert_eq!(migrate(k, SERVICE, "framework", &own), Ok(Outcome::Clean));
    assert_eq!(kc.value("framework").as_deref(), Some(FAKE));
    assert!(!kc.exists(&staging("framework")));

    // Saving over an exposed item replaces it; over a clean one, updates it in place.
    kc.add_with_security_tool("saved", b"old-fake", SECURITY_TOOL);
    save(k, SERVICE, "saved", b"new-fake", &own).unwrap();
    assert_eq!(kc.exposure("saved"), None);
    assert_eq!(kc.value("saved").as_deref(), Some(&b"new-fake"[..]));
    save(k, SERVICE, "saved", b"newer-fake", &own).unwrap();
    assert_eq!(kc.value("saved").as_deref(), Some(&b"newer-fake"[..]));
    save(k, SERVICE, "fresh", FAKE, &own).unwrap();
    assert_eq!(kc.exposure("fresh"), None);

    // Deleting removes the item and any copy.
    k.add(SERVICE, &staging("fresh"), FAKE).unwrap();
    delete(k, SERVICE, "fresh").unwrap();
    assert!(!kc.exists("fresh") && !kc.exists(&staging("fresh")));
    delete(k, SERVICE, "fresh").unwrap();

    // The sweep takes this scope's key and its `scope/…` variables (a copy folded in), and
    // leaves other scopes and missing items alone.
    kc.add_with_security_tool("scope", FAKE, SECURITY_TOOL);
    kc.add_with_security_tool("scope/acct/nonce/KEY/1", FAKE, SECURITY_TOOL);
    k.add(SERVICE, &staging("scope/acct/nonce/KEY/2"), FAKE)
        .unwrap();
    kc.add_with_security_tool("other/acct/nonce/KEY/1", FAKE, SECURITY_TOOL);
    let plan = Plan {
        jev: Some((SERVICE, true)),
        env: Some((SERVICE, true)),
    };
    let swept = sweep(k, "scope", plan, &own);
    let resaved = (SERVICE.to_owned(), Ok(Outcome::Resaved));
    let restored = (SERVICE.to_owned(), Ok(Outcome::Clean));
    assert_eq!(swept, vec![resaved.clone(), resaved, restored]);
    assert_eq!(kc.exposure("scope"), None);
    assert_eq!(kc.exposure("scope/acct/nonce/KEY/1"), None);
    assert_eq!(kc.value("scope/acct/nonce/KEY/2").as_deref(), Some(FAKE));
    assert_eq!(
        kc.exposure("other/acct/nonce/KEY/1"),
        Some("the security tool")
    );
    assert!(sweep(k, "nobody", plan, &own).is_empty());
}

#[test]
#[should_panic(expected = "real OS keychain")]
fn the_login_keychain_is_refused_in_tests() {
    sweep_login("scope", Some(true), true, false);
}
