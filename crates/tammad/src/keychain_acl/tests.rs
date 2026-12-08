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

/// One test for the process-wide gate, so its steps never overlap. It runs in its own process:
/// any other test that stops a daemon releases the gate's waiters (`daemon.rs`), which would
/// end this test's waits early.
#[test]
fn the_start_up_gate_holds_reads_while_a_check_runs_and_never_hangs() {
    if !crate::test_support::isolated(|_| {}) {
        return;
    }
    let short = Duration::from_millis(200);
    assert_eq!(wait_ready(short), Ok(()));

    // A read during start waits for the check and then goes ahead: the hold exists only with
    // the thread that releases it.
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (read_after, after) = std::sync::mpsc::channel();
    spawn_check(
        // `recv` also returns if this test panics and drops `go`, so the check never hangs.
        move || {
            let _ = wait.recv();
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
    assert_eq!(after.recv_timeout(Duration::from_secs(30)).unwrap(), Ok(()));

    // Two checks: reads wait for both. Each check's `then` reports once its hold is dropped, so
    // the steps below wait on the gate's real state, never on a sleep.
    let (go1, wait1) = std::sync::mpsc::channel::<()>();
    let (go2, wait2) = std::sync::mpsc::channel::<()>();
    let (released1, done1) = std::sync::mpsc::channel::<()>();
    let (released2, done2) = std::sync::mpsc::channel::<()>();
    spawn_check(
        move || {
            let _ = wait1.recv();
        },
        move || released1.send(()).unwrap(),
    )
    .unwrap();
    spawn_check(
        move || {
            let _ = wait2.recv();
        },
        move || released2.send(()).unwrap(),
    )
    .unwrap();
    go1.send(()).unwrap();
    done1.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(wait_ready(Duration::from_millis(50)), Err(NotReady));

    // A prompt left open: the wait gives up at its limit, and at once on shutdown.
    let started = Instant::now();
    assert_eq!(wait_ready(short), Err(NotReady));
    assert!(started.elapsed() < Duration::from_secs(2));
    let waiter = std::thread::spawn(|| wait_ready(WAIT_LIMIT));
    std::thread::sleep(Duration::from_millis(50));
    release_waiters();
    assert_eq!(waiter.join().unwrap(), Err(NotReady));

    // Once the last check's hold is dropped, reads go ahead (even after a shutdown released
    // the waiters, a read with no check running is never refused).
    go2.send(()).unwrap();
    done2.recv_timeout(Duration::from_secs(30)).unwrap();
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
    quiet_error: Option<OSStatus>,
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
        match self.quiet_error {
            Some(code) => Err(code),
            None => Ok(f()),
        }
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
fn the_sweep_covers_only_this_state_roots_secret_provider_entries() {
    const SECRETS: &str = tamma_secrets::keychain::TAMMA_SERVICE;
    let store = Fake::default();
    store.add(SECRETS, "abcd:connector.github", FAKE).unwrap();
    store.add(SECRETS, "other:connector.github", FAKE).unwrap();
    let plan = Plan {
        jev: None,
        env: None,
        saqr: None,
        secrets: Some((SECRETS, "abcd:", false)),
    };
    let swept = sweep(&store, "scope", plan, &Identity::default());
    assert_eq!(swept, vec![(SECRETS.to_owned(), Ok(Outcome::Clean))]);
}

#[test]
fn the_sweep_folds_copies_into_their_account_and_skips_missing_items() {
    let store = Fake::default();
    store.add(SERVICE, &staging("scope/a/n/K/1"), FAKE).unwrap();
    store.add(SERVICE, "other/a/n/K/1", FAKE).unwrap();
    let plan = Plan {
        jev: Some((SERVICE, true)),
        env: Some((SERVICE, false)),
        saqr: None,
        secrets: None,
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
    // Fields drop in order: the open handle, then the keychain file, then its folder.
    keychain: SecKeychain,
    _created: CreatedKeychain,
    _dir: tempfile::TempDir,
}

/// A keychain file `security create-keychain` made. Dropping it deletes the keychain, so
/// one that could not be opened or unlocked never stays behind on the machine.
struct CreatedKeychain {
    path: PathBuf,
}

impl Drop for CreatedKeychain {
    fn drop(&mut self) {
        if let Some(path) = self.path.to_str() {
            // Also takes it out of the search list `create-keychain` added it to.
            let _ = security(&["delete-keychain", path]);
        }
        if self.path.exists() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The variable that turns a missing temporary keychain from a NOT RUN into a failure.
const REQUIRE_TEMP_KEYCHAIN: &str = "TAMMA_REQUIRE_TEMP_KEYCHAIN";

/// What a test does when it has no temporary keychain.
#[derive(Debug, PartialEq)]
enum NoKeychain {
    /// Fail the test with this message.
    Fail(String),
    /// Print this message and end the test without running it.
    NotRun(String),
}

fn when_no_keychain(reason: &str, required: Option<&str>) -> NoKeychain {
    if required == Some("1") {
        NoKeychain::Fail(format!(
            "no temporary keychain ({reason}) and {REQUIRE_TEMP_KEYCHAIN}=1"
        ))
    } else {
        NoKeychain::NotRun(format!(
            "NOT RUN ({reason}) — set {REQUIRE_TEMP_KEYCHAIN}=1 to make this a failure"
        ))
    }
}

/// Print why the test is not run, or fail it when `TAMMA_REQUIRE_TEMP_KEYCHAIN=1`.
fn not_run_unless_required(reason: &str) {
    let required = std::env::var(REQUIRE_TEMP_KEYCHAIN).ok();
    match when_no_keychain(reason, required.as_deref()) {
        NoKeychain::Fail(message) => panic!("{message}"),
        NoKeychain::NotRun(message) => eprintln!("{message}"),
    }
}

/// Open and unlock a keychain just created. On failure the keychain is deleted as `created`
/// drops, and the error says which step failed and why.
fn open_and_unlock(
    created: CreatedKeychain,
    password: &str,
) -> Result<(SecKeychain, CreatedKeychain), String> {
    let mut keychain = SecKeychain::open(&created.path).map_err(|e| {
        format!(
            "could not open the temporary keychain {}: {e} (OSStatus {})",
            created.path.display(),
            e.code()
        )
    })?;
    keychain.unlock(Some(password)).map_err(|e| {
        format!(
            "could not unlock the temporary keychain {}: {e} (OSStatus {})",
            created.path.display(),
            e.code()
        )
    })?;
    Ok((keychain, created))
}

impl TempKeychain {
    /// A temporary keychain, or `None` after printing why the test is not run. Fails the
    /// test instead when `TAMMA_REQUIRE_TEMP_KEYCHAIN=1`.
    fn new() -> Option<Self> {
        match Self::make() {
            Ok(kc) => Some(kc),
            Err(reason) => {
                not_run_unless_required(&reason);
                None
            }
        }
    }

    fn make() -> Result<Self, String> {
        let dir =
            tempfile::tempdir().map_err(|e| format!("could not make a temporary folder: {e}"))?;
        let path = dir.path().join("tamma-acl-test.keychain-db");
        let path_text = path
            .to_str()
            .ok_or_else(|| format!("the temporary path {} is not UTF-8", path.display()))?
            .to_owned();
        let password = uuid::Uuid::new_v4().simple().to_string();
        security(&["create-keychain", "-p", &password, &path_text])
            .map_err(|e| format!("security create-keychain failed: {e}"))?;
        let (keychain, created) = open_and_unlock(CreatedKeychain { path }, &password)?;
        Ok(Self {
            keychain,
            _created: created,
            _dir: dir,
        })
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

    /// Create the fixture under the test process's own keychain partition. An item created
    /// by the security CLI can require an authorization dialog even when its ACL names
    /// this executable, because the CLI and the test binary have different signing identities.
    fn add_exposed(&self, account: &str, value: &[u8], trusted: &str) {
        use std::ffi::{c_char, CString};
        extern "C" {
            fn SecTrustedApplicationCreateFromPath(
                path: *const c_char,
                app: *mut SecTrustedApplicationRef,
            ) -> OSStatus;
            fn SecAccessCreate(
                label: CFStringRef,
                trusted: CFArrayRef,
                out: *mut SecAccessRef,
            ) -> OSStatus;
            static kSecAttrAccess: CFStringRef;
        }

        let other = CString::new(trusted).unwrap();
        let applications = [ptr::null(), other.as_ptr()].map(|path| {
            let mut app = ptr::null();
            // SAFETY: null designates this process. The other path is a live C string.
            // A successful Create returns one owned Core Foundation object.
            unsafe {
                assert_eq!(SecTrustedApplicationCreateFromPath(path, &mut app), 0);
                CFType::wrap_under_create_rule(app)
            }
        });
        let apps = CFArray::from_CFTypes(&applications);
        let label = CFString::new("Temporary migration fixture");
        let mut raw = ptr::null_mut();
        // SAFETY: the arrays and label outlive Create, which returns an owned access object.
        // The item belongs to this fixture's temporary keychain.
        unsafe {
            assert_eq!(
                SecAccessCreate(
                    label.as_concrete_TypeRef(),
                    apps.as_concrete_TypeRef(),
                    &mut raw
                ),
                0
            );
            let access = SecAccess::wrap_under_create_rule(raw);
            use security_framework_sys::item::{
                kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword,
                kSecUseKeychain, kSecValueData,
            };
            use security_framework_sys::keychain_item::SecItemAdd;
            let pairs = [
                (
                    kSecClass,
                    CFString::wrap_under_get_rule(kSecClassGenericPassword).as_CFType(),
                ),
                (kSecUseKeychain, self.keychain.as_CFType()),
                (kSecAttrAccess, access.as_CFType()),
                (kSecAttrAccount, CFString::new(account).as_CFType()),
                (kSecAttrService, CFString::new(SERVICE).as_CFType()),
                (kSecValueData, CFData::from_buffer(value).as_CFType()),
            ]
            .map(|(key, value)| (CFString::wrap_under_get_rule(key), value));
            let query = CFDictionary::from_CFType_pairs(&pairs);
            assert_eq!(SecItemAdd(query.as_concrete_TypeRef(), ptr::null_mut()), 0);
        }
    }
}

/// Run the security tool. The error carries its exit status and what it wrote to stderr.
fn security(args: &[&str]) -> Result<(), String> {
    let output = Command::new(SECURITY_TOOL)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run {SECURITY_TOOL}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    Err(if stderr.is_empty() {
        format!("{}", output.status)
    } else {
        format!("{}: {stderr}", output.status)
    })
}

#[test]
fn a_missing_temporary_keychain_fails_only_when_required() {
    let reason = "security create-keychain failed: exit status: 1: denied";
    assert_eq!(
        when_no_keychain(reason, Some("1")),
        NoKeychain::Fail(format!(
            "no temporary keychain ({reason}) and TAMMA_REQUIRE_TEMP_KEYCHAIN=1"
        ))
    );
    let not_run = NoKeychain::NotRun(format!(
        "NOT RUN ({reason}) — set TAMMA_REQUIRE_TEMP_KEYCHAIN=1 to make this a failure"
    ));
    for required in [None, Some(""), Some("0"), Some("true")] {
        assert_eq!(when_no_keychain(reason, required), not_run);
    }
}

#[test]
fn a_created_keychain_file_is_removed_when_its_guard_drops() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("not-really-a-keychain.keychain-db");
    std::fs::write(&path, b"stand-in").unwrap();
    drop(CreatedKeychain { path: path.clone() });
    assert!(!path.exists());
}

#[test]
fn a_keychain_that_cannot_be_unlocked_is_deleted_and_the_reason_given() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tamma-acl-unlock-test.keychain-db");
    let password = uuid::Uuid::new_v4().simple().to_string();
    if let Err(e) = security(&["create-keychain", "-p", &password, path.to_str().unwrap()]) {
        return not_run_unless_required(&format!("security create-keychain failed: {e}"));
    }
    let created = CreatedKeychain { path: path.clone() };
    let wrong = uuid::Uuid::new_v4().simple().to_string();
    assert_ne!(wrong, password);
    let error = open_and_unlock(created, &wrong)
        .err()
        .expect("wrong password");
    assert!(error.contains("could not unlock"), "{error}");
    assert!(error.contains("OSStatus"), "{error}");
    assert!(!path.exists(), "the half-made keychain was left behind");
}

#[test]
fn exposed_items_in_a_temporary_keychain_are_replaced_and_never_lost() {
    let Some(kc) = TempKeychain::new() else {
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
        kc.add_exposed(account, FAKE, other);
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
    kc.add_exposed("saved", b"old-fake", SECURITY_TOOL);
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
    kc.add_exposed("scope", FAKE, SECURITY_TOOL);
    kc.add_exposed("scope/acct/nonce/KEY/1", FAKE, SECURITY_TOOL);
    k.add(SERVICE, &staging("scope/acct/nonce/KEY/2"), FAKE)
        .unwrap();
    kc.add_exposed("other/acct/nonce/KEY/1", FAKE, SECURITY_TOOL);
    let plan = Plan {
        jev: Some((SERVICE, true)),
        env: Some((SERVICE, true)),
        saqr: None,
        secrets: None,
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
    sweep_login("scope", Some(true), true, true, None, false);
}

#[test]
fn a_failed_startup_check_still_releases_readers_and_keeps_later_saves_serialized() {
    use crate::test_support::{isolated, poison};
    if !isolated(|_| {}) {
        return;
    }
    poison(&GATE);
    let hold = Hold::new();
    assert_eq!(wait_ready(Duration::from_millis(1)), Err(NotReady));
    release_waiters();
    assert_eq!(wait_ready(Duration::from_secs(1)), Err(NotReady));
    drop(hold);
    assert_eq!(wait_ready(Duration::ZERO), Ok(()));

    let store = Fake::default();
    poison(&ACCOUNT_LOCKS);
    poison(&account_lock(SERVICE, "fixture"));
    save(&store, SERVICE, "fixture", FAKE, &Identity::default()).unwrap();
    assert_eq!(
        get(&store, SERVICE, "fixture")
            .unwrap()
            .as_deref()
            .map(|s| &s[..]),
        Some(FAKE)
    );
    delete(&store, SERVICE, "fixture").unwrap();
    assert!(get(&store, SERVICE, "fixture").unwrap().is_none());
}

#[test]
fn the_sweep_resaves_an_exposed_saqr_root_key_in_its_own_service() {
    const SAQR: &str = "app.tamma.desktop.test-acl-saqr";
    let store = Fake {
        exposed_adds: true,
        ..Fake::default()
    };
    store.add(SAQR, "scope", FAKE).unwrap();
    store.add(SERVICE, "scope", FAKE).unwrap();
    store.add(SAQR, "other", FAKE).unwrap();
    let plan = Plan {
        jev: None,
        env: None,
        saqr: Some((SAQR, false)),
        secrets: None,
    };
    let swept = sweep(&store, "scope", plan, &me());
    assert_eq!(swept, vec![(SAQR.to_owned(), Ok(Outcome::Resaved))]);
    assert_eq!(&get(&store, SAQR, "scope").unwrap().unwrap()[..], FAKE);
    let removed = store.removed.lock().unwrap().clone();
    assert!(removed.iter().all(|account| account.starts_with("scope")));
    assert!(sweep(&store, "nobody", plan, &me()).is_empty());
}

#[test]
fn a_refused_quiet_check_preserves_the_value_and_reports_the_inspection_failure() {
    let store = Fake {
        quiet_error: Some(-25293),
        ..Default::default()
    };
    store.add(SERVICE, "sample", FAKE).unwrap();
    let inspected = sweep(
        &store,
        "sample",
        Plan {
            jev: Some((SERVICE, false)),
            env: None,
            saqr: None,
            secrets: None,
        },
        &me(),
    );
    assert_eq!(
        inspected,
        vec![(SERVICE.into(), Err(Failure::Inspect(-25293)))]
    );
    assert_eq!(&get(&store, SERVICE, "sample").unwrap().unwrap()[..], FAKE);
    assert!(store.removed.lock().unwrap().is_empty());
}
