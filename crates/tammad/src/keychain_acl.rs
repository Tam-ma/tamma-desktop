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
//! other than this one; or the partition list holds an Apple partition (`apple-tool:`,
//! `apple:`). An item this program added is never exposed, so nothing is re-saved twice.
//!
//! **Replacing** never leaves the value with no item: a copy is added under
//! `<account>.migrating` (trusting only this program), then the old item is deleted, the new
//! one added, and the copy deleted. A copy left by a crash is restored before the account is
//! next read, saved or checked.
//!
//! **At start**, once the daemon accepts connections, it checks its own items (the
//! Fast-decisions key and the provider accounts' secret variables; access lists only, no
//! value). Every Tamma keychain read waits for that check ([`wait_ready`]), so nothing reads an
//! item before it is fixed. An exposed item's value is read in-process from the item checked;
//! the OS may ask the person, and that prompt is never bypassed. With no one to answer (an
//! unattended run, no window session), or for the Fast-decisions key without consent, prompts
//! are turned off for the check: an item that would need one is left as it is, with a warning.
//! Values are never logged or written anywhere else, and their buffers are zeroed. Log lines
//! name the service, never an account.
//!
//! One of the modules in `tammad` that use `unsafe` (Security framework FFI, macOS only): every
//! other module inherits `#![deny(unsafe_code)]` from the crate root.

#![allow(unsafe_code)]

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Condvar, Mutex};

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, TCFType};
use core_foundation::data::{CFData, CFDataRef};
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use security_framework::item::{ItemClass, ItemSearchOptions, Limit};
use security_framework::os::macos::access::SecAccess;
use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
use security_framework::os::macos::keychain_item::SecKeychainItem;
use security_framework_sys::base::{errSecItemNotFound, SecAccessRef, SecKeychainItemRef};
use security_framework_sys::keychain::SecKeychainFindGenericPassword;
use security_framework_sys::keychain_item::{SecKeychainItemDelete, SecKeychainItemFreeContent};
use zeroize::{Zeroize, Zeroizing};

type OSStatus = i32;
type SecAclRef = *const c_void;
type SecTrustedApplicationRef = *const c_void;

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
/// The account suffix of the copy kept while an item is replaced.
const STAGING_SUFFIX: &str = ".migrating";
/// `callerSecuritySession` and `sessionHasGraphicAccess` (Security/AuthSession.h).
const CALLER_SECURITY_SESSION: u32 = u32::MAX;
const SESSION_HAS_GRAPHIC_ACCESS: u32 = 0x0010;

// -- The start-up check gate ----------------------------------------------------------------

static CHECKING: Mutex<bool> = Mutex::new(false);
static CHECKED: Condvar = Condvar::new();

/// Holds every Tamma keychain read ([`wait_ready`]) until dropped: the start-up check.
#[derive(Debug)]
pub(crate) struct Hold(());

/// Starts holding Tamma keychain reads. Dropping the hold (also on a panic) releases them.
pub(crate) fn hold() -> Hold {
    *CHECKING.lock().unwrap_or_else(|p| p.into_inner()) = true;
    Hold(())
}

impl Drop for Hold {
    fn drop(&mut self) {
        *CHECKING.lock().unwrap_or_else(|p| p.into_inner()) = false;
        CHECKED.notify_all();
    }
}

/// Waits while the start-up check runs, so no Tamma item is read before it is fixed.
pub(crate) fn wait_ready() {
    let mut checking = CHECKING.lock().unwrap_or_else(|p| p.into_inner());
    while *checking {
        checking = CHECKED.wait(checking).unwrap_or_else(|p| p.into_inner());
    }
}

// -- Access lists -----------------------------------------------------------------------------

/// Who an item's access list trusts. Never holds the value.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ItemAccess {
    /// One per access-list entry granting a checked right without asking for the keychain
    /// password: the programs it trusts, or `None` for any program.
    pub entries: Vec<Option<Vec<String>>>,
    /// The item's partition list (`teamid:…`, `cdhash:…`, `apple-tool:`, …).
    pub partitions: Vec<String>,
}

impl ItemAccess {
    /// Why programs other than `own` (this program's paths) can read the value or change who
    /// can, if they can.
    pub fn exposure(&self, own: &[String]) -> Option<&'static str> {
        if self.partitions.iter().any(|p| p.starts_with("apple")) {
            return Some("an Apple partition");
        }
        for entry in &self.entries {
            let Some(apps) = entry else {
                return Some("any program");
            };
            if apps.iter().any(|a| a == SECURITY_TOOL) {
                return Some("the security tool");
            }
            if apps.iter().any(|a| !own.contains(a)) {
                return Some("another program");
            }
        }
        None
    }
}

/// This program's paths, as an access list names it.
pub(crate) fn own_identity() -> Vec<String> {
    let mut own = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        own.push(exe.to_string_lossy().into_owned());
        if let Ok(real) = exe.canonicalize() {
            let real = real.to_string_lossy().into_owned();
            if !own.contains(&real) {
                own.push(real);
            }
        }
    }
    own
}

fn status(code: OSStatus) -> Result<(), OSStatus> {
    if code == 0 {
        Ok(())
    } else {
        Err(code)
    }
}

/// Finds an item without reading its value: no prompt.
fn find_item(
    keychain: &SecKeychain,
    service: &str,
    account: &str,
) -> Result<Option<SecKeychainItem>, OSStatus> {
    let mut item: SecKeychainItemRef = ptr::null_mut();
    // SAFETY: the strings outlive the call; null length and data pointers ask for no value.
    let code = unsafe {
        SecKeychainFindGenericPassword(
            keychain.as_CFTypeRef(),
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

/// Reads an item's access list (metadata only).
fn access(item: &SecKeychainItem) -> Result<ItemAccess, OSStatus> {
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
                .push(Some(apps.iter().filter_map(|a| app_path(&a)).collect())),
        }
    }
    Ok(out)
}

/// A trusted application's path.
fn app_path(app: &CFType) -> Option<String> {
    let mut data: CFDataRef = ptr::null();
    // SAFETY: each element of an ACL's application list is a SecTrustedApplication.
    let code = unsafe { SecTrustedApplicationCopyData(app.as_CFTypeRef(), &mut data) };
    if code != 0 || data.is_null() {
        // Unreadable: never this program.
        return Some(String::new());
    }
    // SAFETY: returned retained.
    let data = unsafe { CFData::wrap_under_create_rule(data) };
    let bytes = data.bytes();
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    Some(String::from_utf8_lossy(bytes).into_owned())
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

// -- Values -----------------------------------------------------------------------------------

/// Reads the value of the item in hand. The OS may ask the person first.
fn read_item(item: &SecKeychainItem) -> Result<Zeroizing<Vec<u8>>, OSStatus> {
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

/// Adds an item trusting only this program (and its own partition).
fn add(keychain: &SecKeychain, service: &str, account: &str, value: &[u8]) -> Result<(), OSStatus> {
    keychain
        .add_generic_password(service, account, value)
        .map_err(|e| e.code())
}

fn delete_item(item: &SecKeychainItem) -> Result<(), OSStatus> {
    // SAFETY: a valid item; deleting it does not release our reference.
    status(unsafe { SecKeychainItemDelete(item.as_concrete_TypeRef()) })
}

/// Deletes an account's item if there is one.
fn delete_account(keychain: &SecKeychain, service: &str, account: &str) -> Result<(), OSStatus> {
    match find_item(keychain, service, account)? {
        Some(item) => delete_item(&item),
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
    /// Saved, but the copy could not be deleted; it is removed before the account is next used.
    Cleanup(OSStatus),
}

/// Restores an account from a copy a crash left behind, then deletes the copy.
fn recover(keychain: &SecKeychain, service: &str, account: &str) -> Result<(), Failure> {
    let Some(copy) = find_item(keychain, service, &staging(account)).map_err(Failure::Inspect)?
    else {
        return Ok(());
    };
    if find_item(keychain, service, account)
        .map_err(Failure::Inspect)?
        .is_none()
    {
        let value = read_item(&copy).map_err(Failure::Read)?;
        add(keychain, service, account, &value).map_err(Failure::Add)?;
    }
    delete_item(&copy).map_err(Failure::Cleanup)
}

/// Replaces `old` with a new item holding `value`. There is always an item holding the value.
fn replace(
    keychain: &SecKeychain,
    service: &str,
    account: &str,
    old: &SecKeychainItem,
    value: &[u8],
) -> Result<(), Failure> {
    let copy = staging(account);
    delete_account(keychain, service, &copy).map_err(Failure::Stage)?;
    add(keychain, service, &copy, value).map_err(Failure::Stage)?;
    if let Err(code) = delete_item(old) {
        let _ = delete_account(keychain, service, &copy);
        return Err(Failure::Delete(code));
    }
    add(keychain, service, account, value).map_err(Failure::Add)?;
    delete_account(keychain, service, &copy).map_err(Failure::Cleanup)
}

/// What [`migrate`] did with one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Missing,
    /// Only this program can use it; left alone.
    Clean,
    /// Saved again with an access list that trusts only this program.
    Resaved,
}

/// Replaces an account's item when other programs can read it or change who can.
pub(crate) fn migrate(
    keychain: &SecKeychain,
    service: &str,
    account: &str,
    own: &[String],
) -> Result<Outcome, Failure> {
    recover(keychain, service, account)?;
    let Some(item) = find_item(keychain, service, account).map_err(Failure::Inspect)? else {
        return Ok(Outcome::Missing);
    };
    if access(&item)
        .map_err(Failure::Inspect)?
        .exposure(own)
        .is_none()
    {
        return Ok(Outcome::Clean);
    }
    let value = read_item(&item).map_err(Failure::Read)?;
    replace(keychain, service, account, &item, &value)?;
    Ok(Outcome::Resaved)
}

/// Reads an account's value; `None` when there is no item.
pub(crate) fn get(
    keychain: &SecKeychain,
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
    recover(keychain, service, account)?;
    match find_item(keychain, service, account).map_err(Failure::Inspect)? {
        Some(item) => read_item(&item).map(Some).map_err(Failure::Read),
        None => Ok(None),
    }
}

/// Saves an account's value. An item only this program uses is updated in place; an exposed
/// one is replaced, so the new value never inherits its access list.
pub(crate) fn save(
    keychain: &SecKeychain,
    service: &str,
    account: &str,
    value: &[u8],
    own: &[String],
) -> Result<(), Failure> {
    recover(keychain, service, account)?;
    match find_item(keychain, service, account).map_err(Failure::Inspect)? {
        None => add(keychain, service, account, value).map_err(Failure::Add),
        Some(mut item) => {
            if access(&item)
                .map_err(Failure::Inspect)?
                .exposure(own)
                .is_none()
            {
                item.set_password(value).map_err(|e| Failure::Add(e.code()))
            } else {
                replace(keychain, service, account, &item, value)
            }
        }
    }
}

/// Deletes an account's item and any copy. A missing item is fine.
pub(crate) fn delete(keychain: &SecKeychain, service: &str, account: &str) -> Result<(), Failure> {
    delete_account(keychain, service, account).map_err(Failure::Delete)?;
    delete_account(keychain, service, &staging(account)).map_err(Failure::Cleanup)
}

/// The person's login keychain (the default user keychain).
pub(crate) fn login() -> Result<SecKeychain, OSStatus> {
    SecKeychain::default_for_domain(SecPreferencesDomain::User).map_err(|e| e.code())
}

// -- The start-up check -----------------------------------------------------------------------

/// Accounts under `service` (attributes only), copies folded into their account.
fn accounts(keychain: &SecKeychain, service: &str) -> Result<BTreeSet<String>, OSStatus> {
    let found = ItemSearchOptions::new()
        .class(ItemClass::generic_password())
        .keychains(std::slice::from_ref(keychain))
        .service(service)
        .load_attributes(true)
        .limit(Limit::All)
        .search();
    match found {
        Ok(results) => Ok(results
            .iter()
            .filter_map(|r| r.simplify_dict()?.remove("acct"))
            .map(|a| match a.strip_suffix(STAGING_SUFFIX) {
                Some(base) => base.to_owned(),
                None => a,
            })
            .collect()),
        Err(e) if e.code() == errSecItemNotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e.code()),
    }
}

/// Which services one state root's check covers, and whether each may show a prompt.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Plan<'a> {
    /// The Fast-decisions key (account `scope`).
    pub jev: Option<(&'a str, bool)>,
    /// The provider accounts' secret variables (accounts `scope/…`).
    pub env: Option<(&'a str, bool)>,
}

/// Checks (and where needed replaces) one state root's items. Items that don't exist are not
/// touched. Without leave to prompt, prompts are off while the item is handled.
pub(crate) fn sweep(
    keychain: &SecKeychain,
    scope: &str,
    plan: Plan<'_>,
    own: &[String],
) -> Vec<(String, Result<Outcome, Failure>)> {
    let mut items: Vec<(&str, String, bool)> = Vec::new();
    if let Some((service, prompts)) = plan.jev {
        items.push((service, scope.to_owned(), prompts));
    }
    if let Some((service, prompts)) = plan.env {
        let prefix = format!("{scope}/");
        match accounts(keychain, service) {
            Ok(found) => items.extend(
                found
                    .into_iter()
                    .filter(|a| a.starts_with(&prefix))
                    .map(|a| (service, a, prompts)),
            ),
            Err(code) => tracing::warn!(service, code, "could not list Tamma keychain items"),
        }
    }
    items
        .into_iter()
        .filter_map(|(service, account, prompts)| {
            let _quiet = if prompts {
                None
            } else {
                match SecKeychain::disable_user_interaction() {
                    Ok(lock) => Some(lock),
                    Err(e) => return Some((service.to_owned(), Err(Failure::Inspect(e.code())))),
                }
            };
            let outcome = migrate(keychain, service, &account, own);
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
/// Fast-decisions key is in the keychain. Logs name the service, never an account or a value.
pub(crate) fn sweep_login(scope: &str, jev: Option<bool>, env: bool, unattended: bool) {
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
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    const SERVICE: &str = "app.tamma.desktop.test-acl";
    const FAKE: &[u8] = b"fake-value-for-the-acl-test";

    fn own() -> Vec<String> {
        own_identity()
    }

    #[test]
    fn only_this_program_is_trusted_everything_else_is_exposed() {
        let me = vec!["/Applications/Tamma.app/Contents/MacOS/tammad".to_owned()];
        let clean = ItemAccess {
            entries: vec![Some(me.clone()), Some(Vec::new())],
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
            item.entries = vec![Some(vec![me[0].clone(), other.to_owned()])];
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

    #[test]
    fn reads_wait_while_the_start_up_check_holds_them() {
        wait_ready();
        let held = hold();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            wait_ready();
            tx.send(()).unwrap();
        });
        assert!(rx
            .recv_timeout(std::time::Duration::from_millis(200))
            .is_err());
        drop(held);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        reader.join().unwrap();
    }

    /// A keychain in a temporary folder with a random password, deleted on drop. Never the
    /// person's login keychain.
    struct TempKeychain {
        _dir: tempfile::TempDir,
        path: PathBuf,
        keychain: SecKeychain,
    }

    impl TempKeychain {
        fn new() -> Option<Self> {
            let dir = tempfile::tempdir().ok()?;
            let path = dir.path().join("tamma-acl-test.keychain-db");
            let password = uuid::Uuid::new_v4().simple().to_string();
            if !security(&["create-keychain", "-p", &password, path.to_str()?]) {
                eprintln!("skipped: no temporary keychain on this machine");
                return None;
            }
            let mut keychain = SecKeychain::open(&path).ok()?;
            keychain.unlock(Some(&password)).ok()?;
            Some(Self {
                _dir: dir,
                path,
                keychain,
            })
        }

        fn path(&self) -> &str {
            self.path.to_str().unwrap_or_default()
        }

        fn exposure(&self, account: &str) -> Option<&'static str> {
            let item = find_item(&self.keychain, SERVICE, account)
                .unwrap()
                .expect("item");
            access(&item).unwrap().exposure(&own())
        }

        fn value(&self, account: &str) -> Option<Vec<u8>> {
            let item = find_item(&self.keychain, SERVICE, account).unwrap()?;
            Some(read_item(&item).unwrap().to_vec())
        }

        fn exists(&self, account: &str) -> bool {
            find_item(&self.keychain, SERVICE, account)
                .unwrap()
                .is_some()
        }

        /// Writes an item the way a script would, trusting `trusted` and this test program
        /// (so the test reads it without a prompt).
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
        let Some(kc) = TempKeychain::new() else {
            return;
        };
        // A read that would need a prompt fails instead, so the test never waits on a dialog.
        let _no_prompts = SecKeychain::disable_user_interaction().unwrap();
        let k = &kc.keychain;
        let own = own();

        // Added through the Security framework: only this program. Left alone, every time.
        add(k, SERVICE, "framework", FAKE).unwrap();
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
        add(k, SERVICE, &staging("crashed"), FAKE).unwrap();
        assert_eq!(
            get(k, SERVICE, "crashed")
                .unwrap()
                .as_deref()
                .map(|v| &v[..]),
            Some(FAKE)
        );
        assert!(!kc.exists(&staging("crashed")));
        // A crash before that: the item is still there; the copy is just dropped.
        add(k, SERVICE, &staging("framework"), b"stale").unwrap();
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
        add(k, SERVICE, &staging("fresh"), FAKE).unwrap();
        delete(k, SERVICE, "fresh").unwrap();
        assert!(!kc.exists("fresh") && !kc.exists(&staging("fresh")));
        delete(k, SERVICE, "fresh").unwrap();

        // The sweep takes this scope's key and its `scope/…` variables (a copy folded in), and
        // leaves other scopes and missing items alone.
        kc.add_with_security_tool("scope", FAKE, SECURITY_TOOL);
        kc.add_with_security_tool("scope/acct/nonce/KEY/1", FAKE, SECURITY_TOOL);
        add(k, SERVICE, &staging("scope/acct/nonce/KEY/2"), FAKE).unwrap();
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
}
