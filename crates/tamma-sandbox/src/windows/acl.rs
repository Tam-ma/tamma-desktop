//! The run's grants on its run and scratch folders, and their removal.
//!
//! Exactly what is granted, all for the run's AppContainer SID only:
//!
//! - **Allow** `FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE` on the run
//!   folder, the scratch folder and everything in them. Folders get it with
//!   `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`, so new files inherit it. Never `WRITE_DAC`,
//!   `WRITE_OWNER` or `FILE_DELETE_CHILD` (without that right a child can only be deleted through
//!   its own `DELETE`, which a deny zone takes away).
//! - **Deny** `FILE_WRITE_DATA | FILE_APPEND_DATA | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES | DELETE
//!   | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER` on each *deny zone* (the policy's
//!   `deny_write`, which holds the run's `.git`, and the folder with the probe's copy): explicit,
//!   first in the list, inheritable on folders. Reads stay allowed there.
//!
//! Nothing is granted on toolchains: `C:\Program Files` (Node.js, Git for Windows) and
//! `C:\Windows` already carry Windows' own `ALL APPLICATION PACKAGES` read-and-execute ACE.
//! Toolchains inside the person's profile (`%LOCALAPPDATA%`, `~\.cargo`, `~\.nvm`, …) are
//! **not** granted, so commands that need them fail inside the sandbox. Nothing is ever granted
//! outside the run and scratch folders.
//!
//! How it is applied: Tamma walks the tree itself and edits each object's own security
//! descriptor with `SetKernelObjectSecurity`, which never propagates. `SetNamedSecurityInfo`'s
//! automatic propagation is not used, because Tamma does not rely on how it treats junctions.
//! The walk:
//!
//! - opens every object with `FILE_FLAG_OPEN_REPARSE_POINT` and never edits or enters a reparse
//!   point (junction, symlink, mount point), so a link inside the run can't lead a grant out;
//! - when granting, skips files with more than one hard link (the same file is reachable from
//!   outside the run, for example a package store);
//! - when removing, removes every ACE for the SID (allow or deny, explicit or inherited,
//!   hard-linked or not: removing only takes access away).
//!
//! A failed grant is rolled back before the error is returned.

#![allow(unsafe_code)]

use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE};
use windows_sys::Win32::Security::{
    AclSizeInformation, AddAccessAllowedAceEx, AddAccessDeniedAceEx, AddAce, EqualSid, GetAce,
    GetAclInformation, GetKernelObjectSecurity, GetLengthSid, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, InitializeAcl, InitializeSecurityDescriptor,
    SetKernelObjectSecurity, SetSecurityDescriptorControl, SetSecurityDescriptorDacl, ACE_HEADER,
    ACL, ACL_REVISION, ACL_SIZE_INFORMATION, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION,
    INHERITED_ACE, OBJECT_INHERIT_ACE, PSECURITY_DESCRIPTOR, PSID, SECURITY_DESCRIPTOR,
    SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_APPEND_DATA,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA,
    OPEN_EXISTING, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
};
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION,
};

use super::ffi::{last_error, own, wide_z, AlignedBuf, OsError};

/// What the run's container may do in its run and scratch folders.
pub(crate) const ALLOW: u32 =
    FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE;

/// What it may not do in a deny zone.
pub(crate) const DENY: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | DELETE
    | FILE_DELETE_CHILD
    | WRITE_DAC
    | WRITE_OWNER;

/// Counts from one walk (no paths).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WalkStats {
    pub changed: u64,
    pub unchanged: u64,
    pub skipped_links: u64,
    pub skipped_hard_links: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Allow everywhere, and deny too where the object is in a zone.
    Add,
    Remove,
}

/// Adds the grant to `root` and everything under it, with the deny ACE on everything inside
/// `zones` (folded paths, see [`crate::winplan::fold_path`]). On error, removes it again.
pub(crate) fn apply(root: &Path, sid: PSID, zones: &[String]) -> Result<WalkStats, OsError> {
    match walk(root, sid, zones, Mode::Add) {
        Ok(stats) => Ok(stats),
        Err(e) => {
            let _ = walk(root, sid, zones, Mode::Remove);
            Err(e)
        }
    }
}

/// Removes every ACE for `sid` from `root` and everything under it. Keeps going past single
/// failures and returns the first error at the end.
pub(crate) fn revoke(root: &Path, sid: PSID) -> Result<WalkStats, OsError> {
    walk(root, sid, &[], Mode::Remove)
}

fn in_zone(path: &Path, zones: &[String]) -> bool {
    let Some(p) = path.to_str().and_then(crate::winplan::fold_path) else {
        return false;
    };
    zones.iter().any(|z| crate::winplan::is_within(&p, z))
}

fn walk(root: &Path, sid: PSID, zones: &[String], mode: Mode) -> Result<WalkStats, OsError> {
    let mut stats = WalkStats::default();
    let mut first_err: Option<OsError> = None;
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    // In `Add` mode the first error stops the walk; in `Remove` mode it is kept for the end.
    macro_rules! fail {
        ($e:expr) => {{
            let e: OsError = $e;
            if mode == Mode::Add {
                return Err(e);
            }
            first_err.get_or_insert(e);
        }};
    }
    while let Some(path) = stack.pop() {
        let opened = match open_object(&path) {
            Ok(o) => o,
            Err(e) => {
                fail!(e);
                continue;
            }
        };
        let info = match file_info(&opened) {
            Ok(i) => i,
            Err(e) => {
                fail!(e);
                continue;
            }
        };
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            if path == root {
                return Err(OsError::new("grant_root_is_link"));
            }
            stats.skipped_links += 1;
            continue;
        }
        let is_dir = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        if mode == Mode::Add && !is_dir && info.nNumberOfLinks > 1 {
            stats.skipped_hard_links += 1;
            continue;
        }
        let want = match mode {
            Mode::Add => Some(in_zone(&path, zones)),
            Mode::Remove => None,
        };
        match edit_dacl(opened.as_raw_handle(), sid, want, is_dir) {
            Ok(true) => stats.changed += 1,
            Ok(false) => stats.unchanged += 1,
            Err(e) => fail!(e),
        }
        drop(opened);
        if is_dir {
            // `read_dir` lists names only; each child is opened again without following links.
            match std::fs::read_dir(&path) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(entry) => stack.push(entry.path()),
                            Err(e) => fail!(e.into()),
                        }
                    }
                }
                Err(e) => fail!(e.into()),
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(stats),
    }
}

/// Opens an object itself (never a link's target) for reading and changing its DACL.
pub(crate) fn open_object(path: &Path) -> Result<OwnedHandle, OsError> {
    let name = wide_z(path.as_os_str())?;
    // SAFETY: NUL-terminated path; the returned handle is owned below.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    own(h).ok_or_else(|| last_error("open_for_acl"))
}

pub(crate) fn file_info(h: &OwnedHandle) -> Result<BY_HANDLE_FILE_INFORMATION, OsError> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: valid handle opened with FILE_READ_ATTRIBUTES.
    if unsafe { GetFileInformationByHandle(h.as_raw_handle(), &mut info) } == 0 {
        return Err(last_error("file_info"));
    }
    Ok(info)
}

/// The object's DACL descriptor (self-relative).
fn read_sd(h: HANDLE) -> Result<AlignedBuf, OsError> {
    let mut needed = 0u32;
    // SAFETY: size query.
    let ok = unsafe {
        GetKernelObjectSecurity(
            h,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    if ok == 0 {
        let err = last_error("get_object_security_size");
        if err.code != ERROR_INSUFFICIENT_BUFFER {
            return Err(err);
        }
    }
    let mut buf = AlignedBuf::new(needed.max(64) as usize);
    let len = buf.len_bytes() as u32;
    // SAFETY: the buffer holds `len` bytes.
    let ok = unsafe {
        GetKernelObjectSecurity(
            h,
            DACL_SECURITY_INFORMATION,
            buf.as_mut_ptr(),
            len,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(last_error("get_object_security"));
    }
    Ok(buf)
}

/// Pointers to each ACE of `acl`.
///
/// # Safety
/// `acl` must be a valid ACL that outlives the returned pointers.
unsafe fn aces(acl: *const ACL) -> Result<Vec<*mut core::ffi::c_void>, OsError> {
    let mut info = ACL_SIZE_INFORMATION::default();
    if GetAclInformation(
        acl,
        (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
        size_of::<ACL_SIZE_INFORMATION>() as u32,
        AclSizeInformation,
    ) == 0
    {
        return Err(last_error("acl_info"));
    }
    let mut out = Vec::with_capacity(info.AceCount as usize);
    for i in 0..info.AceCount {
        let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
        if GetAce(acl, i, &mut ace) == 0 {
            return Err(last_error("get_ace"));
        }
        out.push(ace);
    }
    Ok(out)
}

/// One of our ACEs as found on an object: `(type, flags, mask)`.
pub(crate) type Seen = (u32, u32, u32);

/// `Some((type, flags, mask))` when `ace` is an allow or deny ACE for `sid`.
///
/// # Safety
/// `ace` must point at a valid ACE.
unsafe fn ours(ace: *mut core::ffi::c_void, sid: PSID) -> Option<Seen> {
    let header = &*(ace as *const ACE_HEADER);
    let kind = u32::from(header.AceType);
    if kind != ACCESS_ALLOWED_ACE_TYPE && kind != ACCESS_DENIED_ACE_TYPE {
        return None;
    }
    // ACCESS_ALLOWED_ACE and ACCESS_DENIED_ACE: header, mask, then the SID.
    let base = ace.cast::<u8>().add(size_of::<ACE_HEADER>());
    let mask = *(base as *const u32);
    let ace_sid = base.add(size_of::<u32>()) as PSID;
    if EqualSid(ace_sid, sid) == 0 {
        return None;
    }
    Some((kind, u32::from(header.AceFlags), mask))
}

/// The DACL of an open object: `(descriptor buffer, dacl, control)`. `dacl` is null for a NULL
/// DACL (everyone has access; never edited).
fn dacl_of(h: HANDLE) -> Result<(AlignedBuf, *mut ACL, u16), OsError> {
    let sd = read_sd(h)?;
    let psd = sd.as_ptr().cast_mut() as PSECURITY_DESCRIPTOR;
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: `psd` is the self-relative descriptor just read; the out-pointers point into it.
    unsafe {
        if GetSecurityDescriptorDacl(psd, &mut present, &mut dacl, &mut defaulted) == 0 {
            return Err(last_error("get_dacl"));
        }
        if GetSecurityDescriptorControl(psd, &mut control, &mut revision) == 0 {
            return Err(last_error("get_sd_control"));
        }
    }
    if present == 0 {
        dacl = std::ptr::null_mut();
    }
    Ok((sd, dacl, control))
}

/// Our ACEs on one object, in order.
pub(crate) fn our_aces(path: &Path, sid: PSID) -> Result<Vec<Seen>, OsError> {
    let h = open_object(path)?;
    let (_sd, dacl, _) = dacl_of(h.as_raw_handle())?;
    if dacl.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `dacl` points into `_sd`, alive for this scope.
    let list = unsafe { aces(dacl)? };
    // SAFETY: each pointer is an ACE inside `dacl`.
    Ok(list
        .into_iter()
        .filter_map(|a| unsafe { ours(a, sid) })
        .collect())
}

fn inherit_flags(is_dir: bool) -> u32 {
    if is_dir {
        OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
    } else {
        0
    }
}

/// The explicit ACEs of ours an object should carry, in order: deny (in a zone), then allow.
pub(crate) fn wanted(zone: bool, is_dir: bool) -> Vec<Seen> {
    let flags = inherit_flags(is_dir);
    let mut v = Vec::new();
    if zone {
        v.push((ACCESS_DENIED_ACE_TYPE, flags, DENY));
    }
    v.push((ACCESS_ALLOWED_ACE_TYPE, flags, ALLOW));
    v
}

/// Rewrites the DACL. `want = Some(zone)`: our explicit deny (zones only) goes first, our allow
/// after the other explicit ACEs and before the inherited ones (canonical order), and any other
/// copy of ours goes. `want = None`: every ACE for the SID goes. Returns whether it changed.
fn edit_dacl(h: HANDLE, sid: PSID, want: Option<bool>, is_dir: bool) -> Result<bool, OsError> {
    let (_sd, dacl, control) = dacl_of(h)?;
    if dacl.is_null() {
        // A NULL DACL already allows everyone; adding an ACE would restrict it. Leave it.
        return Ok(false);
    }
    // SAFETY: `dacl` points into `_sd`, alive for this scope.
    let list = unsafe { aces(dacl)? };
    let mut keep = Vec::with_capacity(list.len());
    let mut seen = Vec::new();
    for &ace in &list {
        // SAFETY: an ACE inside `dacl`.
        match unsafe { ours(ace, sid) } {
            Some(s) => seen.push(s),
            None => keep.push(ace),
        }
    }
    let target = want.map(|zone| wanted(zone, is_dir)).unwrap_or_default();
    if seen == target {
        return Ok(false);
    }

    // SAFETY: `dacl` is valid; `sid` is a valid SID.
    let (old_size, acl_revision, sid_len) = unsafe {
        (
            usize::from((*dacl).AclSize),
            u32::from((*dacl).AclRevision).max(ACL_REVISION),
            GetLengthSid(sid) as usize,
        )
    };
    let per_ace = size_of::<ACE_HEADER>() + size_of::<u32>() + sid_len;
    let new_size = (old_size + 2 * per_ace + 3) & !3;
    if new_size > usize::from(u16::MAX) {
        return Err(OsError::new("acl_too_large"));
    }
    let mut new_acl = AlignedBuf::new(new_size);
    let new_ptr = new_acl.as_mut_ptr() as *mut ACL;
    // SAFETY: the buffer holds `new_size` bytes.
    if unsafe { InitializeAcl(new_ptr, new_size as u32, acl_revision) } == 0 {
        return Err(last_error("init_acl"));
    }
    let flags = inherit_flags(is_dir);
    if want == Some(true) {
        // SAFETY: the ACL has room for it.
        if unsafe { AddAccessDeniedAceEx(new_ptr, acl_revision, flags, DENY, sid) } == 0 {
            return Err(last_error("add_denied_ace"));
        }
    }
    let mut allow_added = want.is_none();
    for &ace in &keep {
        // SAFETY: an ACE inside `dacl`.
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        if !allow_added && u32::from(header.AceFlags) & INHERITED_ACE != 0 {
            add_allowed(new_ptr, acl_revision, flags, sid)?;
            allow_added = true;
        }
        // SAFETY: copies one complete ACE into an ACL with room for it.
        let ok = unsafe {
            AddAce(
                new_ptr,
                acl_revision,
                u32::MAX,
                ace,
                u32::from(header.AceSize),
            )
        };
        if ok == 0 {
            return Err(last_error("add_ace"));
        }
    }
    if !allow_added {
        add_allowed(new_ptr, acl_revision, flags, sid)?;
    }

    let mut abs = SECURITY_DESCRIPTOR::default();
    let pabs = (&mut abs as *mut SECURITY_DESCRIPTOR).cast::<core::ffi::c_void>();
    let keep_bits = control & (SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED);
    // SAFETY: `abs` and `new_acl` outlive the SetKernelObjectSecurity call.
    unsafe {
        if InitializeSecurityDescriptor(pabs, SECURITY_DESCRIPTOR_REVISION) == 0 {
            return Err(last_error("init_sd"));
        }
        if SetSecurityDescriptorDacl(pabs, 1, new_ptr, 0) == 0 {
            return Err(last_error("set_sd_dacl"));
        }
        if SetSecurityDescriptorControl(pabs, SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED, keep_bits)
            == 0
        {
            return Err(last_error("set_sd_control"));
        }
        if SetKernelObjectSecurity(h, DACL_SECURITY_INFORMATION, pabs) == 0 {
            return Err(last_error("set_object_dacl"));
        }
    }
    Ok(true)
}

fn add_allowed(acl: *mut ACL, revision: u32, flags: u32, sid: PSID) -> Result<(), OsError> {
    // SAFETY: the ACL was sized for our ACEs.
    if unsafe { AddAccessAllowedAceEx(acl, revision, flags, ALLOW, sid) } == 0 {
        return Err(last_error("add_allowed_ace"));
    }
    Ok(())
}
