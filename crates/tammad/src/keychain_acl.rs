//! Tamma's macOS keychain items: saved, read and deleted through the Security framework, and
//! saved again when programs other than Tamma can read them without asking.
//!
//! An item Tamma adds through the Security framework trusts only the program that added it.
//! Clicking "Always Allow" when `security find-generic-password -w` asks for an item, or
//! writing the item with `security add-generic-password -T /usr/bin/security`, adds the
//! `security` tool to its access list and `apple-tool:` to its partition list. From then on any
//! process running as the person can print the value with no prompt. Updating such an item in
//! place keeps that access list, so saving a value over an exposed item replaces the item.
//!
//! **Exposed** means: an access-list entry that hands out the value or changes the access list
//! (`decrypt`, `export`, `any`, `change_acl`, `change_owner`) trusts any program, or a program
//! not proven to be Tamma; or the partition list holds an Apple partition (`apple-tool:`,
//! `apple:`). Tamma is [`Identity`]: this program, the `tammad` and `tamma` beside it (the
//! installed `tamma` command is a link to the bundled one), and, for a signed build, any program
//! whose recorded code requirement is exactly the designated requirement of one of those.
//! Anything else fails closed.
//!
//! **Replacing** never leaves the value with no item: a copy is added under
//! `<account>.migrating` (trusting only this program), then the old item is deleted, the new
//! one added, and the copy deleted. A copy left by a crash is restored before the account is
//! next read, saved or checked. Deleting removes the copy first, so a deleted value never comes
//! back. Every operation on one account holds that account's lock, so a read never restores a
//! copy another thread is still using.
//!
//! **At start**, a thread checks the daemon's own items (the Fast-decisions key, the Saqr root
//! key, the provider accounts' secret variables and the entries Tamma's secret providers saved;
//! access lists only, no value). Every Tamma keychain read waits
//! for it ([`wait_ready`]), at most [`WAIT_LIMIT`], and not past shutdown. An exposed item's
//! value is read in-process from the item checked; the OS may ask the person, and that prompt
//! is never bypassed. With no one to answer (an unattended run, no window session), or for the
//! Fast-decisions key without consent, prompts are off for the check: an item that would need
//! one is left as it is, with a warning. Values are never logged or written anywhere else, and
//! their buffers are zeroed. Log lines name the service, never an account.
//!
//! One of the modules in `tammad` that use `unsafe` (Security framework FFI, macOS only): every
//! other module inherits `#![deny(unsafe_code)]` from the crate root.

#![allow(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, TCFType};
use core_foundation::data::{CFData, CFDataRef};
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use core_foundation::url::CFURL;
use security_framework::item::{ItemClass, ItemSearchOptions, Limit};
use security_framework::os::macos::access::SecAccess;
use security_framework::os::macos::code_signing::{Flags, SecCode, SecStaticCode};
use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
use security_framework::os::macos::keychain_item::SecKeychainItem;
use security_framework_sys::base::{errSecItemNotFound, SecAccessRef, SecKeychainItemRef};
use security_framework_sys::keychain::SecKeychainFindGenericPassword;
use security_framework_sys::keychain_item::{SecKeychainItemDelete, SecKeychainItemFreeContent};
use zeroize::{Zeroize, Zeroizing};

type OSStatus = i32;
type SecAclRef = *const c_void;
type SecTrustedApplicationRef = *const c_void;
type SecRequirementRef = *const c_void;

#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecKeychainItemCopyAccess(item: SecKeychainItemRef, access: *mut SecAccessRef) -> OSStatus;
    fn SecKeychainItemCopyContent(
        item: SecKeychainItemRef,
        item_class: *mut u32,
        attributes: *mut c_void,
        length: *mut u32,
        data: *mut *mut c_void,
    ) -> OSStatus;
    fn SecAccessCopyACLList(access: SecAccessRef, list: *mut CFArrayRef) -> OSStatus;
    fn SecACLCopyAuthorizations(acl: SecAclRef) -> CFArrayRef;
    fn SecACLCopyContents(
        acl: SecAclRef,
        applications: *mut CFArrayRef,
        description: *mut CFStringRef,
        prompt: *mut u16,
    ) -> OSStatus;
    fn SecTrustedApplicationCopyData(
        app: SecTrustedApplicationRef,
        data: *mut CFDataRef,
    ) -> OSStatus;
    fn SecTrustedApplicationCopyRequirement(
        app: SecTrustedApplicationRef,
        requirement: *mut SecRequirementRef,
    ) -> OSStatus;
    fn SecRequirementCopyString(
        requirement: SecRequirementRef,
        flags: u32,
        text: *mut CFStringRef,
    ) -> OSStatus;
    fn SecCodeCopyDesignatedRequirement(
        code: *const c_void,
        flags: u32,
        requirement: *mut SecRequirementRef,
    ) -> OSStatus;
    fn SessionGetInfo(session: u32, session_id: *mut u32, attributes: *mut u32) -> OSStatus;
}

/// The `security` command-line tool.
const SECURITY_TOOL: &str = "/usr/bin/security";
/// Rights that hand out the value or let a program change who gets it.
const CHECKED_RIGHTS: [&str; 6] = [
    "ACLAuthorizationDecrypt",
    "ACLAuthorizationExportClear",
    "ACLAuthorizationExportWrapped",
    "ACLAuthorizationAny",
    "ACLAuthorizationChangeACL",
    "ACLAuthorizationChangeOwner",
];
const PARTITION_RIGHT: &str = "ACLAuthorizationPartitionID";
/// `kSecKeychainPromptRequirePassphrase`: the entry asks for the keychain password.
const PROMPT_REQUIRE_PASSPHRASE: u16 = 0x0001;
/// `errSecInteractionNotAllowed`: the read needed a prompt while prompts were off.
const INTERACTION_NOT_ALLOWED: OSStatus = -25308;
/// `errSecDuplicateItem`.
#[cfg(test)]
const DUPLICATE_ITEM: OSStatus = -25299;
/// The account suffix of the copy kept while an item is replaced.
const STAGING_SUFFIX: &str = ".migrating";
/// `callerSecuritySession` and `sessionHasGraphicAccess` (Security/AuthSession.h).
const CALLER_SECURITY_SESSION: u32 = u32::MAX;
const SESSION_HAS_GRAPHIC_ACCESS: u32 = 0x0010;
/// The longest a keychain read waits for the start-up check (a prompt may be open).
pub(crate) const WAIT_LIMIT: Duration = Duration::from_secs(60);

// -- The start-up check gate ----------------------------------------------------------------

#[derive(Debug, Default)]
struct Gate {
    /// Checks running.
    checks: usize,
    /// The daemon is shutting down: waiting reads give up.
    released: bool,
}

static GATE: Mutex<Gate> = Mutex::new(Gate {
    checks: 0,
    released: false,
});
static GATE_CHANGED: Condvar = Condvar::new();

/// Counts one running check until dropped (also on a panic).
#[derive(Debug)]
struct Hold(());

impl Hold {
    fn new() -> Self {
        let mut gate = GATE.lock().unwrap_or_else(|p| p.into_inner());
        gate.checks += 1;
        gate.released = false;
        Hold(())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut gate = GATE.lock().unwrap_or_else(|p| p.into_inner());
        gate.checks = gate.checks.saturating_sub(1);
        GATE_CHANGED.notify_all();
    }
}

/// Runs `check` on its own thread, holding Tamma's keychain reads until it returns (or
/// panics), then runs `then` (which may read). The hold exists only with the thread that
/// releases it: nothing can wait on a check that never runs.
pub(crate) fn spawn_check(
    check: impl FnOnce() + Send + 'static,
    then: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    let hold = Hold::new();
    std::thread::Builder::new()
        .name("tammad-keychain-check".into())
        .spawn(move || {
            {
                let _hold = hold;
                check();
            }
            then();
        })
        .map(drop)
}

/// The start-up check was still running after [`WAIT_LIMIT`], or the daemon is shutting down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NotReady;

/// Waits while a start-up check runs, so no Tamma item is read before it is fixed. Gives up
/// after `limit`, or as soon as [`release_waiters`] is called.
pub(crate) fn wait_ready(limit: Duration) -> Result<(), NotReady> {
    let deadline = Instant::now() + limit;
    let mut gate = GATE.lock().unwrap_or_else(|p| p.into_inner());
    loop {
        if gate.checks == 0 {
            return Ok(());
        }
        if gate.released {
            return Err(NotReady);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(NotReady);
        }
        gate = GATE_CHANGED
            .wait_timeout(gate, left)
            .unwrap_or_else(|p| p.into_inner())
            .0;
    }
}

/// Shutdown: reads waiting on the start-up check give up now, so quitting never waits on a
/// keychain prompt.
pub(crate) fn release_waiters() {
    GATE.lock().unwrap_or_else(|p| p.into_inner()).released = true;
    GATE_CHANGED.notify_all();
}

// -- One lock per account ---------------------------------------------------------------------

/// One lock per `(service, account)`.
type AccountLocks = BTreeMap<(String, String), Arc<Mutex<()>>>;

static ACCOUNT_LOCKS: Mutex<AccountLocks> = Mutex::new(BTreeMap::new());

/// The lock every operation on `service`/`account` (and its copy) holds.
fn account_lock(service: &str, account: &str) -> Arc<Mutex<()>> {
    ACCOUNT_LOCKS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry((service.to_owned(), account.to_owned()))
        .or_default()
        .clone()
}

fn locked<R>(service: &str, account: &str, f: impl FnOnce() -> R) -> R {
    let lock = account_lock(service, account);
    let _held = lock.lock().unwrap_or_else(|p| p.into_inner());
    f()
}

// -- Who is Tamma -----------------------------------------------------------------------------

/// A program an access list trusts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrustedApp {
    pub path: String,
    /// Its recorded code requirement, as text.
    pub requirement: Option<String>,
}

/// Tamma's own programs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Identity {
    pub paths: BTreeSet<String>,
    /// The designated requirements of this program and the `tammad`/`tamma` beside it, as the
    /// Security framework prints them. Signed builds only: an ad-hoc or unsigned build matches
    /// by path alone.
    pub requirements: BTreeSet<String>,
}

impl Identity {
    /// Whether `app` is proven to be Tamma: its path is one of ours, or its recorded code
    /// requirement is, byte for byte, the designated requirement of one of our programs.
    /// Nothing is parsed, so nothing else ever counts. Fails closed.
    pub fn owns(&self, app: &TrustedApp) -> bool {
        if app.path == SECURITY_TOOL {
            return false;
        }
        self.paths.contains(&app.path)
            || app
                .requirement
                .as_ref()
                .is_some_and(|r| self.requirements.contains(r))
    }
}

/// This program's identity: its own path and the `tammad`/`tamma` beside it (as given and as
/// resolved), and the designated requirements of those programs when they are signed.
pub(crate) fn own_identity() -> Identity {
    let mut paths = BTreeSet::new();
    let mut programs = Vec::new();
    let mut add = |p: &std::path::Path| {
        paths.insert(p.to_string_lossy().into_owned());
        if let Ok(real) = p.canonicalize() {
            paths.insert(real.to_string_lossy().into_owned());
            programs.push(real);
        }
    };
    if let Ok(exe) = std::env::current_exe() {
        add(&exe);
        for dir in [
            exe.parent().map(|d| d.to_path_buf()),
            exe.canonicalize()
                .ok()
                .and_then(|r| r.parent().map(|d| d.to_path_buf())),
        ]
        .into_iter()
        .flatten()
        {
            for name in ["tammad", "tamma"] {
                add(&dir.join(name));
            }
        }
    }
    let mut requirements = BTreeSet::new();
    if let Ok(me) = SecCode::for_self(Flags::NONE) {
        requirements.extend(designated_requirement(me.as_CFTypeRef()));
    }
    for program in programs {
        let Some(url) = CFURL::from_path(&program, false) else {
            continue;
        };
        if let Ok(code) = SecStaticCode::from_path(&url, Flags::NONE) {
            requirements.extend(designated_requirement(code.as_CFTypeRef()));
        }
    }
    // An ad-hoc build's requirement is its code hash: such builds match by path only.
    requirements.retain(|r| !r.is_empty() && !r.starts_with("cdhash "));
    Identity {
        paths,
        requirements,
    }
}

/// The designated requirement of a code object (`SecCode` or `SecStaticCode`), as text.
fn designated_requirement(code: *const c_void) -> Option<String> {
    let mut requirement: SecRequirementRef = ptr::null();
    // SAFETY: `code` is a valid code object; the requirement comes back retained or null.
    let status = unsafe { SecCodeCopyDesignatedRequirement(code, 0, &mut requirement) };
    if status != 0 || requirement.is_null() {
        return None;
    }
    requirement_string(requirement)
}

/// A retained requirement's text (`SecRequirementCopyString`, default flags). Releases it.
fn requirement_string(requirement: SecRequirementRef) -> Option<String> {
    // SAFETY: non-null and retained by the caller's copy call.
    let requirement = unsafe { CFType::wrap_under_create_rule(requirement) };
    let mut text: CFStringRef = ptr::null();
    // SAFETY: a valid requirement; the string comes back retained or null.
    let status = unsafe { SecRequirementCopyString(requirement.as_CFTypeRef(), 0, &mut text) };
    if status != 0 || text.is_null() {
        return None;
    }
    // SAFETY: non-null and retained.
    Some(unsafe { CFString::wrap_under_create_rule(text) }.to_string())
}

// -- Access lists -----------------------------------------------------------------------------

/// Who an item's access list trusts. Never holds the value.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ItemAccess {
    /// One per access-list entry granting a checked right without asking for the keychain
    /// password: the programs it trusts, or `None` for any program.
    pub entries: Vec<Option<Vec<TrustedApp>>>,
    /// The item's partition list (`teamid:…`, `cdhash:…`, `apple-tool:`, …).
    pub partitions: Vec<String>,
}

impl ItemAccess {
    /// Why programs other than Tamma can read the value or change who can, if they can.
    pub fn exposure(&self, own: &Identity) -> Option<&'static str> {
        if self.partitions.iter().any(|p| p.starts_with("apple")) {
            return Some("an Apple partition");
        }
        for entry in &self.entries {
            let Some(apps) = entry else {
                return Some("any program");
            };
            if apps.iter().any(|a| a.path == SECURITY_TOOL) {
                return Some("the security tool");
            }
            if apps.iter().any(|a| !own.owns(a)) {
                return Some("another program");
            }
        }
        None
    }
}

fn status(code: OSStatus) -> Result<(), OSStatus> {
    if code == 0 {
        Ok(())
    } else {
        Err(code)
    }
}

/// Reads an item's access list (metadata only).
fn read_access(item: &SecKeychainItem) -> Result<ItemAccess, OSStatus> {
    let mut raw: SecAccessRef = ptr::null_mut();
    // SAFETY: `item` is a valid keychain item; the access comes back retained.
    status(unsafe { SecKeychainItemCopyAccess(item.as_concrete_TypeRef(), &mut raw) })?;
    // SAFETY: returned retained above.
    let access = unsafe { SecAccess::wrap_under_create_rule(raw) };
    let mut list: CFArrayRef = ptr::null();
    // SAFETY: `access` is valid; the list comes back retained.
    status(unsafe { SecAccessCopyACLList(access.as_concrete_TypeRef(), &mut list) })?;
    if list.is_null() {
        return Ok(ItemAccess::default());
    }
    // SAFETY: non-null and returned retained above.
    let list: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(list) };
    let mut out = ItemAccess::default();
    for acl in list.iter() {
        let acl = acl.as_CFTypeRef();
        // SAFETY: each element of the list is a SecACL; the array comes back retained or null.
        let rights = unsafe { SecACLCopyAuthorizations(acl) };
        // Unknown rights count as all of them.
        let rights: Option<Vec<String>> = (!rights.is_null()).then(|| {
            // SAFETY: non-null and retained.
            let rights: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(rights) };
            rights.iter().map(|r| r.to_string()).collect()
        });
        let mut apps: CFArrayRef = ptr::null();
        let mut description: CFStringRef = ptr::null();
        let mut prompt: u16 = 0;
        // SAFETY: out-pointers are valid; results come back retained or null.
        status(unsafe { SecACLCopyContents(acl, &mut apps, &mut description, &mut prompt) })?;
        let apps = (!apps.is_null())
            // SAFETY: non-null and retained.
            .then(|| unsafe { CFArray::<CFType>::wrap_under_create_rule(apps) });
        let description = (!description.is_null())
            // SAFETY: non-null and retained.
            .then(|| unsafe { CFString::wrap_under_create_rule(description) });
        let has = |right: &str| rights.as_ref().is_none_or(|r| r.iter().any(|x| x == right));
        if rights
            .as_ref()
            .is_some_and(|r| r.iter().any(|x| x == PARTITION_RIGHT))
        {
            if let Some(description) = description {
                out.partitions
                    .extend(partitions_from_description(&description.to_string()));
            }
            continue;
        }
        if !CHECKED_RIGHTS.iter().any(|r| has(r)) {
            continue;
        }
        match apps {
            None if prompt & PROMPT_REQUIRE_PASSPHRASE == 0 => out.entries.push(None),
            None => {}
            Some(apps) => out
                .entries
                .push(Some(apps.iter().map(|a| trusted_app(&a)).collect())),
        }
    }
    Ok(out)
}

/// A trusted application's path and recorded code requirement. Unreadable parts are empty,
/// which never proves the program is Tamma.
fn trusted_app(app: &CFType) -> TrustedApp {
    let mut data: CFDataRef = ptr::null();
    // SAFETY: each element of an ACL's application list is a SecTrustedApplication.
    let code = unsafe { SecTrustedApplicationCopyData(app.as_CFTypeRef(), &mut data) };
    let path = if code == 0 && !data.is_null() {
        // SAFETY: returned retained.
        let data = unsafe { CFData::wrap_under_create_rule(data) };
        let bytes = data.bytes();
        let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        String::new()
    };
    TrustedApp {
        path,
        requirement: requirement_text(app),
    }
}

fn requirement_text(app: &CFType) -> Option<String> {
    let mut requirement: SecRequirementRef = ptr::null();
    // SAFETY: a SecTrustedApplication; the requirement comes back retained or null.
    let code =
        unsafe { SecTrustedApplicationCopyRequirement(app.as_CFTypeRef(), &mut requirement) };
    if code != 0 || requirement.is_null() {
        return None;
    }
    requirement_string(requirement)
}

/// The partition list stored in an ACL description: a hex-encoded property list
/// `{Partitions: [...]}`.
pub(crate) fn partitions_from_description(description: &str) -> Vec<String> {
    let Some(bytes) = hex::decode(description.trim()).ok() else {
        return apple_partitions_in(description);
    };
    let parsed = core_foundation::propertylist::create_with_data(CFData::from_buffer(&bytes), 0)
        .ok()
        .and_then(|(raw, _)| {
            // SAFETY: a property list returned retained (create rule).
            let plist = unsafe { CFType::wrap_under_create_rule(raw) };
            let dict = plist.downcast_into::<CFDictionary>()?;
            let key = CFString::from_static_string("Partitions");
            let value = dict.find(key.as_CFTypeRef())?;
            // SAFETY: a value held by the dictionary.
            let value = unsafe { CFType::wrap_under_get_rule(*value) };
            let array = value.downcast_into::<CFArray>()?;
            Some(
                array
                    .iter()
                    // SAFETY: an element held by the array.
                    .map(|p| unsafe { CFType::wrap_under_get_rule(*p) })
                    .filter_map(|p| p.downcast::<CFString>().map(|s| s.to_string()))
                    .collect::<Vec<_>>(),
            )
        });
    match parsed {
        Some(list) => list,
        None => apple_partitions_in(&String::from_utf8_lossy(&bytes)),
    }
}

/// Apple partitions named in text of an unknown encoding.
fn apple_partitions_in(text: &str) -> Vec<String> {
    ["apple-tool:", "apple:"]
        .into_iter()
        .filter(|p| text.contains(p))
        .map(str::to_owned)
        .collect()
}

// -- The store --------------------------------------------------------------------------------

/// The keychain operations replacing and recovery are built from. The login keychain (and a
/// temporary one in tests) through the Security framework; an in-memory fake in tests.
pub(crate) trait Store {
    type Item;
    /// Finds an item without reading its value: no prompt.
    fn find(&self, service: &str, account: &str) -> Result<Option<Self::Item>, OSStatus>;
    /// The item's access list (metadata only).
    fn access(&self, item: &Self::Item) -> Result<ItemAccess, OSStatus>;
    /// The value of the item in hand. The OS may ask the person first.
    fn read(&self, item: &Self::Item) -> Result<Zeroizing<Vec<u8>>, OSStatus>;
    /// Adds an item trusting only this program.
    fn add(&self, service: &str, account: &str, value: &[u8]) -> Result<(), OSStatus>;
    /// Changes the value of an item in place (its access list stays).
    fn update(&self, item: &mut Self::Item, value: &[u8]) -> Result<(), OSStatus>;
    fn remove(&self, item: &Self::Item) -> Result<(), OSStatus>;
    /// The accounts under `service` (attributes only).
    fn accounts(&self, service: &str) -> Result<BTreeSet<String>, OSStatus>;
    /// Runs `f` with keychain prompts off: a read that needs one fails instead.
    fn without_prompts<R>(&self, f: impl FnOnce() -> R) -> Result<R, OSStatus>;
}

impl Store for SecKeychain {
    type Item = SecKeychainItem;

    fn find(&self, service: &str, account: &str) -> Result<Option<SecKeychainItem>, OSStatus> {
        let mut item: SecKeychainItemRef = ptr::null_mut();
        // SAFETY: the strings outlive the call; null length and data pointers ask for no value.
        let code = unsafe {
            SecKeychainFindGenericPassword(
                self.as_CFTypeRef(),
                service.len() as u32,
                service.as_ptr().cast(),
                account.len() as u32,
                account.as_ptr().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut item,
            )
        };
        if code == errSecItemNotFound {
            return Ok(None);
        }
        status(code)?;
        // SAFETY: a found item is returned retained (create rule).
        Ok(Some(unsafe {
            SecKeychainItem::wrap_under_create_rule(item)
        }))
    }

    fn access(&self, item: &SecKeychainItem) -> Result<ItemAccess, OSStatus> {
        read_access(item)
    }

    fn read(&self, item: &SecKeychainItem) -> Result<Zeroizing<Vec<u8>>, OSStatus> {
        let mut len: u32 = 0;
        let mut data: *mut c_void = ptr::null_mut();
        // SAFETY: a valid item; `len` and `data` receive the value.
        status(unsafe {
            SecKeychainItemCopyContent(
                item.as_concrete_TypeRef(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut len,
                &mut data,
            )
        })?;
        if data.is_null() {
            return Ok(Zeroizing::new(Vec::new()));
        }
        // SAFETY: the framework returned `len` bytes at `data`, ours until freed below.
        let raw = unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), len as usize) };
        let value = Zeroizing::new(raw.to_vec());
        raw.zeroize();
        // SAFETY: frees the buffer returned above.
        unsafe { SecKeychainItemFreeContent(ptr::null_mut(), data) };
        Ok(value)
    }

    fn add(&self, service: &str, account: &str, value: &[u8]) -> Result<(), OSStatus> {
        self.add_generic_password(service, account, value)
            .map_err(|e| e.code())
    }

    fn update(&self, item: &mut SecKeychainItem, value: &[u8]) -> Result<(), OSStatus> {
        item.set_password(value).map_err(|e| e.code())
    }

    fn remove(&self, item: &SecKeychainItem) -> Result<(), OSStatus> {
        // SAFETY: a valid item; deleting it does not release our reference.
        status(unsafe { SecKeychainItemDelete(item.as_concrete_TypeRef()) })
    }

    fn accounts(&self, service: &str) -> Result<BTreeSet<String>, OSStatus> {
        let found = ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .keychains(std::slice::from_ref(self))
            .service(service)
            .load_attributes(true)
            .limit(Limit::All)
            .search();
        match found {
            Ok(results) => Ok(results
                .iter()
                .filter_map(|r| r.simplify_dict()?.remove("acct"))
                .collect()),
            Err(e) if e.code() == errSecItemNotFound => Ok(BTreeSet::new()),
            Err(e) => Err(e.code()),
        }
    }

    fn without_prompts<R>(&self, f: impl FnOnce() -> R) -> Result<R, OSStatus> {
        let _quiet = SecKeychain::disable_user_interaction().map_err(|e| e.code())?;
        Ok(f())
    }
}

/// Deletes an account's item if there is one.
fn delete_account<S: Store>(store: &S, service: &str, account: &str) -> Result<(), OSStatus> {
    match store.find(service, account)? {
        Some(item) => store.remove(&item),
        None => Ok(()),
    }
}

fn staging(account: &str) -> String {
    format!("{account}{STAGING_SUFFIX}")
}

/// A failed step. Carries the OS status, never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// An item or its access list could not be looked up.
    Inspect(OSStatus),
    /// The value could not be read (it needed a prompt, or the person said no). Unchanged.
    Read(OSStatus),
    /// The copy could not be added. Unchanged.
    Stage(OSStatus),
    /// The old item could not be deleted. Unchanged; the copy is removed.
    Delete(OSStatus),
    /// The new item could not be added. The value is kept in the copy and restored before the
    /// account is next used.
    Add(OSStatus),
    /// Done, but the copy could not be deleted; it is dealt with before the account is next
    /// used.
    Cleanup(OSStatus),
}

/// Restores an account from a copy a crash left behind, then deletes the copy. The caller
/// holds the account's lock.
fn recover<S: Store>(store: &S, service: &str, account: &str) -> Result<(), Failure> {
    let Some(copy) = store
        .find(service, &staging(account))
        .map_err(Failure::Inspect)?
    else {
        return Ok(());
    };
    if store
        .find(service, account)
        .map_err(Failure::Inspect)?
        .is_none()
    {
        let value = store.read(&copy).map_err(Failure::Read)?;
        store.add(service, account, &value).map_err(Failure::Add)?;
    }
    store.remove(&copy).map_err(Failure::Cleanup)
}

/// Replaces `old` with a new item holding `value`; there is always an item holding the value.
/// The caller holds the account's lock.
fn replace<S: Store>(
    store: &S,
    service: &str,
    account: &str,
    old: &S::Item,
    value: &[u8],
) -> Result<(), Failure> {
    let copy = staging(account);
    delete_account(store, service, &copy).map_err(Failure::Stage)?;
    store.add(service, &copy, value).map_err(Failure::Stage)?;
    if let Err(code) = store.remove(old) {
        let _ = delete_account(store, service, &copy);
        return Err(Failure::Delete(code));
    }
    store.add(service, account, value).map_err(Failure::Add)?;
    delete_account(store, service, &copy).map_err(Failure::Cleanup)
}

/// What [`migrate`] did with one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Missing,
    /// Only Tamma can use it; left alone.
    Clean,
    /// Saved again with an access list that trusts only this program.
    Resaved,
}

/// Replaces an account's item when programs other than Tamma can read it or change who can.
pub(crate) fn migrate<S: Store>(
    store: &S,
    service: &str,
    account: &str,
    own: &Identity,
) -> Result<Outcome, Failure> {
    locked(service, account, || {
        recover(store, service, account)?;
        let Some(item) = store.find(service, account).map_err(Failure::Inspect)? else {
            return Ok(Outcome::Missing);
        };
        if store
            .access(&item)
            .map_err(Failure::Inspect)?
            .exposure(own)
            .is_none()
        {
            return Ok(Outcome::Clean);
        }
        let value = store.read(&item).map_err(Failure::Read)?;
        replace(store, service, account, &item, &value)?;
        Ok(Outcome::Resaved)
    })
}

/// Reads an account's value; `None` when there is no item.
pub(crate) fn get<S: Store>(
    store: &S,
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
    locked(service, account, || {
        recover(store, service, account)?;
        match store.find(service, account).map_err(Failure::Inspect)? {
            Some(item) => store.read(&item).map(Some).map_err(Failure::Read),
            None => Ok(None),
        }
    })
}

/// Saves an account's value. An item only Tamma uses is updated in place; an exposed one is
/// replaced, so the new value never inherits its access list.
pub(crate) fn save<S: Store>(
    store: &S,
    service: &str,
    account: &str,
    value: &[u8],
    own: &Identity,
) -> Result<(), Failure> {
    locked(service, account, || {
        recover(store, service, account)?;
        match store.find(service, account).map_err(Failure::Inspect)? {
            None => store.add(service, account, value).map_err(Failure::Add),
            Some(mut item) => {
                if store
                    .access(&item)
                    .map_err(Failure::Inspect)?
                    .exposure(own)
                    .is_none()
                {
                    store.update(&mut item, value).map_err(Failure::Add)
                } else {
                    replace(store, service, account, &item, value)
                }
            }
        }
    })
}

/// Deletes an account's value: the copy first, so a crash never brings a deleted value back.
pub(crate) fn delete<S: Store>(store: &S, service: &str, account: &str) -> Result<(), Failure> {
    locked(service, account, || {
        delete_account(store, service, &staging(account)).map_err(Failure::Cleanup)?;
        delete_account(store, service, account).map_err(Failure::Delete)
    })
}

/// The person's login keychain (the default user keychain).
pub(crate) fn login() -> Result<SecKeychain, OSStatus> {
    SecKeychain::default_for_domain(SecPreferencesDomain::User).map_err(|e| e.code())
}

// -- The start-up check -----------------------------------------------------------------------

/// Which services one state root's check covers, and whether each may show a prompt.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Plan<'a> {
    /// The Fast-decisions key (account `scope`).
    pub jev: Option<(&'a str, bool)>,
    /// The provider accounts' secret variables (accounts `scope/…`).
    pub env: Option<(&'a str, bool)>,
    /// The Saqr root key (account `scope`).
    pub saqr: Option<(&'a str, bool)>,
    /// Entries Tamma's secret providers saved for this state root (`tamma_secrets`: service,
    /// account prefix `<secret scope>:`): connector credentials, the Fast-decisions key's
    /// entries and secrets an agent asked to keep in the keychain.
    pub secrets: Option<(&'a str, &'a str, bool)>,
}

/// Checks (and where needed replaces) one state root's items. Items that don't exist are not
/// touched. Without leave to prompt, prompts are off while the item is handled.
pub(crate) fn sweep<S: Store>(
    store: &S,
    scope: &str,
    plan: Plan<'_>,
    own: &Identity,
) -> Vec<(String, Result<Outcome, Failure>)> {
    let mut items: Vec<(&str, String, bool)> = Vec::new();
    // The Fast-decisions key's own prompt leave (consent) covers its secret-provider entries too.
    let jev_prompts = plan.jev.is_some_and(|(_, prompts)| prompts);
    if let Some((service, prompts)) = plan.jev {
        items.push((service, scope.to_owned(), prompts));
    }
    if let Some((service, prompts)) = plan.saqr {
        items.push((service, scope.to_owned(), prompts));
    }
    let env = plan
        .env
        .map(|(service, prompts)| (service, format!("{scope}/"), prompts));
    let secrets = plan
        .secrets
        .map(|(service, prefix, prompts)| (service, prefix.to_owned(), prompts));
    for (service, prefix, prompts) in env.into_iter().chain(secrets) {
        match store.accounts(service) {
            Ok(found) => items.extend(
                found
                    .into_iter()
                    .map(|a| match a.strip_suffix(STAGING_SUFFIX) {
                        Some(base) => base.to_owned(),
                        None => a,
                    })
                    .filter(|a| a.starts_with(&prefix))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .map(|a| {
                        let prompts = if a.contains(":decisions.jev.") {
                            prompts && jev_prompts
                        } else {
                            prompts
                        };
                        (service, a, prompts)
                    }),
            ),
            Err(code) => tracing::warn!(service, code, "could not list Tamma keychain items"),
        }
    }
    items
        .into_iter()
        .filter_map(|(service, account, prompts)| {
            let outcome = if prompts {
                migrate(store, service, &account, own)
            } else {
                store
                    .without_prompts(|| migrate(store, service, &account, own))
                    .unwrap_or_else(|code| Err(Failure::Inspect(code)))
            };
            (outcome != Ok(Outcome::Missing)).then(|| (service.to_owned(), outcome))
        })
        .collect()
}

/// Whether someone can answer a keychain prompt: this process's security session has a
/// window server.
fn has_window_session() -> bool {
    let mut id = 0u32;
    let mut attributes = 0u32;
    // SAFETY: out-pointers are valid.
    let code = unsafe { SessionGetInfo(CALLER_SECURITY_SESSION, &mut id, &mut attributes) };
    code == 0 && attributes & SESSION_HAS_GRAPHIC_ACCESS != 0
}

/// The start-up check on the person's login keychain. `jev` is `Some(consent)` when the
/// Fast-decisions key is in the keychain; `saqr` when the Saqr root key is. Logs name the
/// service, never an account or a value.
pub(crate) fn sweep_login(
    scope: &str,
    jev: Option<bool>,
    saqr: bool,
    env: bool,
    secrets: Option<&str>,
    unattended: bool,
) {
    tamma_core::os_keychain::forbid_in_tests("keychain access-list check");
    let keychain = match login() {
        Ok(keychain) => keychain,
        Err(code) => {
            tracing::warn!(code, "login keychain unavailable");
            return;
        }
    };
    let prompts = !unattended && has_window_session();
    let plan = Plan {
        jev: jev.map(|consent| (crate::decisions::keychain::SERVICE, prompts && consent)),
        env: env.then_some((crate::provider_keychain::SERVICE, prompts)),
        saqr: saqr.then_some((crate::decisions::keychain::SAQR_SERVICE, prompts)),
        secrets: secrets.map(|prefix| (tamma_secrets::keychain::TAMMA_SERVICE, prefix, prompts)),
    };
    for (service, outcome) in sweep(&keychain, scope, plan, &own_identity()) {
        match outcome {
            Ok(Outcome::Resaved) => tracing::warn!(
                service,
                "a Tamma keychain item other programs could read was saved again for Tamma alone"
            ),
            Ok(_) => {}
            Err(Failure::Read(INTERACTION_NOT_ALLOWED)) => tracing::warn!(
                service,
                "a Tamma keychain item other programs can read was left as it is: saving it again \
                 needs a keychain prompt, and none can be shown now"
            ),
            Err(Failure::Add(code)) => tracing::error!(
                service,
                code,
                "a Tamma keychain item could not be saved again; its value is kept in a copy and \
                 restored before it is next used"
            ),
            Err(failure) => tracing::warn!(
                service,
                ?failure,
                "a Tamma keychain item other programs can read was left as it is"
            ),
        }
    }
}

#[cfg(test)]
mod tests;
