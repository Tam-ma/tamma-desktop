//! Re-saves Tamma's macOS keychain items that other programs can read without asking.
//!
//! An item Tamma saves through the Security framework trusts only the program that saved it.
//! Clicking "Always Allow" when `security find-generic-password -w` asks for an item, or
//! writing the item with `security add-generic-password -T /usr/bin/security`, adds the
//! `security` tool to its access list and `apple-tool:` to its partition list. From then on
//! any process running as the person can print the value with no prompt.
//!
//! At start, the daemon looks at the access list of its own Fast-decisions (Jev) key and its
//! provider accounts' secret variables (attributes only: no value is read, nothing is shown).
//! When one trusts `/usr/bin/security`, any program, or the `apple-tool:` partition, the value
//! is read in-process through the Security framework (the OS may ask the person; that prompt
//! is never bypassed), the item is deleted, and it is added again, so the new item trusts only
//! this program. The value is never logged or written anywhere else, and its buffers are zeroed.
//!
//! One of the modules in `tammad` that use `unsafe` (Security framework FFI, macOS only): every
//! other module inherits `#![deny(unsafe_code)]` from the crate root.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;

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
}

/// The `security` command-line tool.
const SECURITY_TOOL: &str = "/usr/bin/security";
/// The partition of Apple's command-line tools, `security` among them.
const APPLE_TOOL_PARTITION: &str = "apple-tool:";
/// Access-list rights that hand out the value.
const READ_RIGHTS: [&str; 3] = [
    "ACLAuthorizationDecrypt",
    "ACLAuthorizationExportClear",
    "ACLAuthorizationAny",
];
const PARTITION_RIGHT: &str = "ACLAuthorizationPartitionID";
/// `kSecKeychainPromptRequirePassphrase`: the entry asks for the keychain password.
const PROMPT_REQUIRE_PASSPHRASE: u16 = 0x0001;

/// Who an item's access list lets read its value. Never holds the value.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ItemAccess {
    /// One entry per access-list entry that hands out the value without asking: the programs
    /// it trusts, or `None` for any program.
    pub readers: Vec<Option<Vec<String>>>,
    /// The item's partition list (`teamid:…`, `cdhash:…`, `apple-tool:`, …).
    pub partitions: Vec<String>,
}

impl ItemAccess {
    /// Why programs other than Tamma can read the value without a prompt, if they can.
    pub fn exposure(&self) -> Option<&'static str> {
        if self.partitions.iter().any(|p| p == APPLE_TOOL_PARTITION) {
            return Some("the apple-tool: partition");
        }
        for readers in &self.readers {
            match readers {
                None => return Some("any program"),
                Some(apps) if apps.iter().any(|a| a == SECURITY_TOOL) => {
                    return Some("the security tool")
                }
                Some(_) => {}
            }
        }
        None
    }
}

/// What [`migrate`] did with one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Missing,
    /// Only Tamma can read it; left alone.
    Clean,
    /// Saved again with an access list that trusts only this program.
    Resaved,
}

/// A failed step. Carries the OS status, never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The access list could not be read.
    Inspect(OSStatus),
    /// The value could not be read (the person may have said no); the item is unchanged.
    Read(OSStatus),
    /// The old item could not be deleted; it is unchanged.
    Delete(OSStatus),
    /// The old item is deleted but the new one could not be added: the value is gone.
    Add(OSStatus),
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
    // SAFETY: returned retained above.
    let list: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(list) };
    let mut out = ItemAccess::default();
    for acl in list.iter() {
        let acl = acl.as_CFTypeRef();
        // SAFETY: each element of the list is a SecACL; the array comes back retained.
        let rights: CFArray<CFString> =
            unsafe { CFArray::wrap_under_create_rule(SecACLCopyAuthorizations(acl)) };
        let rights: Vec<String> = rights.iter().map(|r| r.to_string()).collect();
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
        if rights.iter().any(|r| r == PARTITION_RIGHT) {
            if let Some(description) = description {
                out.partitions
                    .extend(partitions_from_description(&description.to_string()));
            }
            continue;
        }
        if !rights.iter().any(|r| READ_RIGHTS.contains(&r.as_str())) {
            continue;
        }
        match apps {
            None if prompt & PROMPT_REQUIRE_PASSPHRASE == 0 => out.readers.push(None),
            None => {}
            Some(apps) => out
                .readers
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
        return None;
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
        return apple_tool_in(description);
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
        None => apple_tool_in(&String::from_utf8_lossy(&bytes)),
    }
}

/// `apple-tool:` when the text names it: an unknown encoding still catches that partition.
fn apple_tool_in(text: &str) -> Vec<String> {
    if text.contains(APPLE_TOOL_PARTITION) {
        vec![APPLE_TOOL_PARTITION.to_owned()]
    } else {
        Vec::new()
    }
}

/// Reads a value in-process. The OS may ask the person first.
fn read_value(
    keychain: &SecKeychain,
    service: &str,
    account: &str,
) -> Result<Zeroizing<Vec<u8>>, OSStatus> {
    let mut len: u32 = 0;
    let mut data: *mut c_void = ptr::null_mut();
    // SAFETY: the strings outlive the call; `len` and `data` receive the value.
    status(unsafe {
        SecKeychainFindGenericPassword(
            keychain.as_CFTypeRef(),
            service.len() as u32,
            service.as_ptr().cast(),
            account.len() as u32,
            account.as_ptr().cast(),
            &mut len,
            &mut data,
            ptr::null_mut(),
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

/// Re-saves one item when other programs can read it without a prompt.
pub(crate) fn migrate(
    keychain: &SecKeychain,
    service: &str,
    account: &str,
) -> Result<Outcome, Failure> {
    let Some(item) = find_item(keychain, service, account).map_err(Failure::Inspect)? else {
        return Ok(Outcome::Missing);
    };
    if access(&item)
        .map_err(Failure::Inspect)?
        .exposure()
        .is_none()
    {
        return Ok(Outcome::Clean);
    }
    let value = read_value(keychain, service, account).map_err(Failure::Read)?;
    // SAFETY: a valid item; deleting it does not release our reference.
    status(unsafe { SecKeychainItemDelete(item.as_concrete_TypeRef()) })
        .map_err(Failure::Delete)?;
    drop(item);
    // A new item trusts only the program that adds it (this one), with its own partition.
    let added = keychain
        .add_generic_password(service, account, &value)
        .or_else(|_| keychain.add_generic_password(service, account, &value));
    drop(value);
    added.map_err(|e| Failure::Add(e.code()))?;
    Ok(Outcome::Resaved)
}

/// Accounts of the items under `service` in `keychain` (attributes only).
fn accounts(keychain: &SecKeychain, service: &str) -> Result<Vec<String>, OSStatus> {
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
            .collect()),
        Err(e) if e.code() == errSecItemNotFound => Ok(Vec::new()),
        Err(e) => Err(e.code()),
    }
}

/// The items of one state root: the Jev key (account `scope`) and the provider accounts'
/// secret variables (accounts `scope/…`).
pub(crate) fn sweep(
    keychain: &SecKeychain,
    scope: &str,
    jev_service: Option<&str>,
    env_service: Option<&str>,
) -> Vec<(String, Result<Outcome, Failure>)> {
    let mut items: Vec<(&str, String)> = Vec::new();
    if let Some(service) = jev_service {
        items.push((service, scope.to_owned()));
    }
    if let Some(service) = env_service {
        let prefix = format!("{scope}/");
        match accounts(keychain, service) {
            Ok(found) => items.extend(
                found
                    .into_iter()
                    .filter(|a| a.starts_with(&prefix))
                    .map(|a| (service, a)),
            ),
            Err(code) => tracing::warn!(code, "could not list provider keychain items"),
        }
    }
    items
        .into_iter()
        .map(|(service, account)| {
            let outcome = migrate(keychain, service, &account);
            (service.to_owned(), outcome)
        })
        .collect()
}

/// Runs [`sweep`] on the person's login keychain and logs what happened (never a value).
pub(crate) fn sweep_login(scope: &str, jev: bool, provider_env: bool) {
    tamma_core::os_keychain::forbid_in_tests("keychain access-list migration");
    let keychain = match SecKeychain::default_for_domain(SecPreferencesDomain::User) {
        Ok(keychain) => keychain,
        Err(e) => {
            tracing::warn!(code = e.code(), "login keychain unavailable");
            return;
        }
    };
    let jev = jev.then_some(crate::decisions::keychain::SERVICE);
    let env = provider_env.then_some(crate::provider_keychain::SERVICE);
    for (service, outcome) in sweep(&keychain, scope, jev, env) {
        match outcome {
            Ok(Outcome::Resaved) => tracing::warn!(
                service,
                "a keychain item other programs could read was saved again for Tamma alone"
            ),
            Ok(_) => {}
            Err(Failure::Add(code)) => tracing::error!(
                service,
                code,
                "a keychain item was removed but could not be saved again; save it again in Settings"
            ),
            Err(failure) => tracing::warn!(
                service,
                ?failure,
                "a keychain item other programs can read was left as it is"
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

    #[test]
    fn exposure_flags_the_security_tool_any_program_and_the_apple_tool_partition() {
        let tamma = || {
            Some(vec![
                "/Applications/Tamma.app/Contents/MacOS/tammad".to_owned()
            ])
        };
        let clean = ItemAccess {
            readers: vec![tamma()],
            partitions: vec!["teamid:ABCDE12345".into()],
        };
        assert_eq!(clean.exposure(), None);
        assert_eq!(ItemAccess::default().exposure(), None);

        let mut tool = clean.clone();
        tool.readers = vec![Some(vec![
            "/Applications/Tamma.app/Contents/MacOS/tammad".into(),
            SECURITY_TOOL.into(),
        ])];
        assert_eq!(tool.exposure(), Some("the security tool"));

        let mut anyone = clean.clone();
        anyone.readers.push(None);
        assert_eq!(anyone.exposure(), Some("any program"));

        let mut partition = clean.clone();
        partition.partitions.push(APPLE_TOOL_PARTITION.into());
        assert_eq!(partition.exposure(), Some("the apple-tool: partition"));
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

        fn access(&self, account: &str) -> ItemAccess {
            let item = find_item(&self.keychain, SERVICE, account)
                .unwrap()
                .expect("item");
            access(&item).unwrap()
        }

        /// Writes an item the way a script would: `security add-generic-password -T
        /// /usr/bin/security`, also trusting this test program so it can read it unasked.
        fn add_with_security_tool(&self, account: &str) {
            let exe = std::env::current_exe().unwrap();
            assert!(security(&[
                "add-generic-password",
                "-s",
                SERVICE,
                "-a",
                account,
                "-w",
                std::str::from_utf8(FAKE).unwrap(),
                "-T",
                SECURITY_TOOL,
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
    fn exposed_items_in_a_temporary_keychain_are_saved_again_for_this_program_alone() {
        let Some(kc) = TempKeychain::new() else {
            return;
        };
        // A read that would need a prompt fails instead, so the test never waits on a dialog.
        let _no_prompts = SecKeychain::disable_user_interaction().unwrap();

        // Saved through the Security framework: only this program reads it unasked. Left alone.
        kc.keychain
            .add_generic_password(SERVICE, "framework", FAKE)
            .unwrap();
        let fresh = kc.access("framework");
        assert_eq!(fresh.exposure(), None, "{fresh:?}");
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            fresh.readers,
            vec![Some(vec![exe.to_string_lossy().into_owned()])]
        );
        assert_eq!(
            migrate(&kc.keychain, SERVICE, "framework"),
            Ok(Outcome::Clean)
        );
        assert_eq!(
            migrate(&kc.keychain, SERVICE, "absent"),
            Ok(Outcome::Missing)
        );

        // Written by the `security` tool trusting itself: re-saved, same value, tool gone.
        kc.add_with_security_tool("cli");
        assert_eq!(kc.access("cli").exposure(), Some("the security tool"));
        assert_eq!(migrate(&kc.keychain, SERVICE, "cli"), Ok(Outcome::Resaved));
        let after = kc.access("cli");
        assert_eq!(after.exposure(), None, "{after:?}");
        assert_eq!(&read_value(&kc.keychain, SERVICE, "cli").unwrap()[..], FAKE);

        // The sweep takes this scope's Jev account and its `scope/…` variables only.
        kc.add_with_security_tool("scope");
        kc.add_with_security_tool("scope/acct/nonce/KEY/1");
        kc.add_with_security_tool("other/acct/nonce/KEY/1");
        let swept = sweep(&kc.keychain, "scope", Some(SERVICE), Some(SERVICE));
        assert_eq!(
            swept,
            vec![
                (SERVICE.to_owned(), Ok(Outcome::Resaved)),
                (SERVICE.to_owned(), Ok(Outcome::Resaved)),
            ]
        );
        assert_eq!(kc.access("scope").exposure(), None);
        assert_eq!(kc.access("scope/acct/nonce/KEY/1").exposure(), None);
        assert_eq!(
            kc.access("other/acct/nonce/KEY/1").exposure(),
            Some("the security tool")
        );
    }

    #[test]
    #[should_panic(expected = "real OS keychain")]
    fn the_login_keychain_is_refused_in_tests() {
        sweep_login("scope", true, true);
    }
}
