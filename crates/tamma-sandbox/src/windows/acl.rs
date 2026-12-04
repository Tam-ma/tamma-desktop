//! Grants on the run and scratch folders, and their removal.
//!
//! Exactly what is granted:
//!
//! - **AppContainer mode:** one `ACCESS_ALLOWED` ACE for the run's AppContainer SID with
//!   *modify* rights (`FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE |
//!   FILE_DELETE_CHILD`; never `WRITE_DAC` or `WRITE_OWNER`). Folders get it with
//!   `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`, so files the run creates inherit it.
//! - **Fallback mode:** a Low mandatory label (`SYSTEM_MANDATORY_LABEL_NO_WRITE_UP`), so the
//!   low-integrity token may write there.
//!
//! Nothing is granted on toolchains: `C:\Program Files` (Node.js, Git for Windows) and
//! `C:\Windows` already carry Windows' own `ALL APPLICATION PACKAGES` read-and-execute ACE.
//! Toolchains inside the person's profile (`%LOCALAPPDATA%`, `%APPDATA%`, `~\.cargo`, …) are
//! **not** granted: the self-test then finds the toolchain blocked and the backend falls back
//! (unverified).
//!
//! How it is applied: Tamma walks the tree itself and edits each object's own security
//! descriptor with `SetKernelObjectSecurity`, which never propagates. `SetNamedSecurityInfo`'s
//! automatic propagation is not used, because Tamma does not rely on how it treats junctions.
//! The walk:
//!
//! - opens every object with `FILE_FLAG_OPEN_REPARSE_POINT` and never edits or enters a
//!   reparse point (junction, symlink, mount point), so a link inside the run can't lead a
//!   grant outside it;
//! - when granting, skips files with more than one hard link (the same file is also reachable
//!   from outside the run, for example a package store);
//! - when removing, removes every ACE for the SID (explicit or inherited, hard-linked or not:
//!   removing can only take access away).
//!
//! A failed grant is rolled back before the error is returned.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE};
use windows_sys::Win32::Security::{
    AclSizeInformation, AddAccessAllowedAceEx, AddAce, AddMandatoryAce, EqualSid, GetAce,
    GetAclInformation, GetKernelObjectSecurity, GetLengthSid, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, GetSecurityDescriptorSacl, InitializeAcl,
    InitializeSecurityDescriptor, SetKernelObjectSecurity, SetSecurityDescriptorControl,
    SetSecurityDescriptorDacl, SetSecurityDescriptorSacl, ACE_HEADER, ACL, ACL_REVISION,
    ACL_SIZE_INFORMATION, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, INHERITED_ACE,
    LABEL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_DESCRIPTOR, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
};
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION, SYSTEM_MANDATORY_LABEL_ACE_TYPE,
    SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
};

use super::ffi::{last_error, own, wide_z, AlignedBuf};
use super::token::LOW_RID;
use crate::SandboxError;

/// The rights an AppContainer gets on the run and scratch folders.
pub(crate) const MODIFY: u32 =
    FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE | FILE_DELETE_CHILD;

/// What a walk adds or removes.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Grant {
    /// An allow ACE for this AppContainer SID.
    Container(PSID),
    /// A Low mandatory label (fallback mode).
    LowLabel,
}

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
    Add,
    Remove,
}

/// Adds `grant` to `root` and everything under it. On error, removes it again.
pub(crate) fn apply(root: &Path, grant: Grant) -> Result<WalkStats, SandboxError> {
    match walk(root, grant, Mode::Add) {
        Ok(stats) => Ok(stats),
        Err(e) => {
            let _ = walk(root, grant, Mode::Remove);
            Err(e)
        }
    }
}

/// Removes `grant` from `root` and everything under it. Keeps going past single failures and
/// returns the first error at the end.
pub(crate) fn revoke(root: &Path, grant: Grant) -> Result<WalkStats, SandboxError> {
    walk(root, grant, Mode::Remove)
}

fn walk(root: &Path, grant: Grant, mode: Mode) -> Result<WalkStats, SandboxError> {
    let mut stats = WalkStats::default();
    let mut first_err: Option<SandboxError> = None;
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let opened = match open_object(&path, grant) {
            Ok(o) => o,
            Err(e) => {
                if mode == Mode::Add {
                    return Err(e);
                }
                first_err.get_or_insert(e);
                continue;
            }
        };
        let info = match file_info(&opened) {
            Ok(i) => i,
            Err(e) => {
                if mode == Mode::Add {
                    return Err(e);
                }
                first_err.get_or_insert(e);
                continue;
            }
        };
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            if path == root {
                return Err(SandboxError::Refused("grant_root_is_link"));
            }
            stats.skipped_links += 1;
            continue;
        }
        let is_dir = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        if mode == Mode::Add && !is_dir && info.nNumberOfLinks > 1 {
            stats.skipped_hard_links += 1;
            continue;
        }
        let edited = match grant {
            Grant::Container(sid) => edit_dacl(opened.as_raw_handle(), sid, mode, is_dir),
            Grant::LowLabel => edit_label(opened.as_raw_handle(), mode, is_dir),
        };
        match edited {
            Ok(true) => stats.changed += 1,
            Ok(false) => stats.unchanged += 1,
            Err(e) => {
                if mode == Mode::Add {
                    return Err(e);
                }
                first_err.get_or_insert(e);
            }
        }
        drop(opened);
        if is_dir {
            // `read_dir` lists names only; each child is opened again without following links.
            match std::fs::read_dir(&path) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(entry) => stack.push(entry.path()),
                            Err(e) => {
                                if mode == Mode::Add {
                                    return Err(e.into());
                                }
                                first_err.get_or_insert(e.into());
                            }
                        }
                    }
                }
                Err(e) => {
                    if mode == Mode::Add {
                        return Err(e.into());
                    }
                    first_err.get_or_insert(e.into());
                }
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(stats),
    }
}

fn open_object(path: &Path, grant: Grant) -> Result<OwnedHandle, SandboxError> {
    let name = wide_z(OsStr::new(path.as_os_str()))?;
    let access = READ_CONTROL
        | FILE_READ_ATTRIBUTES
        | match grant {
            Grant::Container(_) => WRITE_DAC,
            Grant::LowLabel => WRITE_OWNER,
        };
    // SAFETY: NUL-terminated path; the returned handle is owned below.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    own(h).ok_or_else(|| last_error("open_for_acl"))
}

fn file_info(h: &OwnedHandle) -> Result<BY_HANDLE_FILE_INFORMATION, SandboxError> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: valid handle opened with FILE_READ_ATTRIBUTES.
    if unsafe { GetFileInformationByHandle(h.as_raw_handle(), &mut info) } == 0 {
        return Err(last_error("file_info"));
    }
    Ok(info)
}

/// The object's security descriptor for `what` (self-relative).
fn read_sd(h: HANDLE, what: u32) -> Result<AlignedBuf, SandboxError> {
    let mut needed = 0u32;
    // SAFETY: size query.
    let ok = unsafe { GetKernelObjectSecurity(h, what, std::ptr::null_mut(), 0, &mut needed) };
    if ok == 0 {
        let err = last_error("get_object_security_size");
        if !matches!(err, SandboxError::Os { code, .. } if code == ERROR_INSUFFICIENT_BUFFER) {
            return Err(err);
        }
    }
    let mut buf = AlignedBuf::new(needed.max(64) as usize);
    let len = buf.len_bytes() as u32;
    // SAFETY: the buffer holds `len` bytes.
    if unsafe { GetKernelObjectSecurity(h, what, buf.as_mut_ptr(), len, &mut needed) } == 0 {
        return Err(last_error("get_object_security"));
    }
    Ok(buf)
}

/// `(ace pointer, header)` for each ACE of `acl`.
///
/// # Safety
/// `acl` must be a valid ACL that outlives the returned pointers.
unsafe fn aces(acl: *const ACL) -> Result<Vec<*mut core::ffi::c_void>, SandboxError> {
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

/// The SID inside an ACCESS_ALLOWED or SYSTEM_MANDATORY_LABEL ACE (same layout: header, mask,
/// SID).
///
/// # Safety
/// `ace` must point at a valid ACE of one of those two types.
unsafe fn ace_sid(ace: *mut core::ffi::c_void) -> PSID {
    ace.cast::<u8>()
        .add(size_of::<ACE_HEADER>() + size_of::<u32>())
        .cast()
}

/// Rewrites the DACL: in `Add` mode, our explicit ACE goes after the explicit ACEs and before the
/// inherited ones (canonical order) and replaces any earlier copy; in `Remove` mode every ACE
/// for the SID goes. Returns whether anything changed.
fn edit_dacl(h: HANDLE, sid: PSID, mode: Mode, is_dir: bool) -> Result<bool, SandboxError> {
    let sd = read_sd(h, DACL_SECURITY_INFORMATION)?;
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
    if present == 0 || dacl.is_null() {
        // A NULL DACL already allows everyone; adding an ACE would restrict it. Leave it.
        return Ok(false);
    }
    let flags: u32 = if is_dir {
        OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
    } else {
        0
    };
    // SAFETY: `dacl` points into `sd`, alive for this scope.
    let list = unsafe { aces(dacl)? };
    let mut keep = Vec::with_capacity(list.len());
    let mut ours_found = false;
    let mut ours_already_exact = false;
    for &ace in &list {
        // SAFETY: each pointer is an ACE inside `dacl`.
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        let is_ours = u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE
            // SAFETY: an ACCESS_ALLOWED ACE carries its SID after the mask.
            && unsafe { EqualSid(ace_sid(ace), sid) } != 0;
        if is_ours {
            let inherited = u32::from(header.AceFlags) & INHERITED_ACE != 0;
            // SAFETY: ACCESS_ALLOWED layout: the mask follows the header.
            let mask = unsafe { *(ace.cast::<u8>().add(size_of::<ACE_HEADER>()) as *const u32) };
            if mode == Mode::Add
                && !inherited
                && mask == MODIFY
                && u32::from(header.AceFlags) == flags
                && !ours_found
            {
                ours_already_exact = true;
            }
            ours_found = true;
            continue;
        }
        keep.push(ace);
    }
    let dropped = list.len() - keep.len();
    if mode == Mode::Remove && dropped == 0 {
        return Ok(false);
    }
    if mode == Mode::Add && ours_already_exact && dropped == 1 {
        return Ok(false);
    }

    // SAFETY: `dacl` is valid.
    let old_size = unsafe { (*dacl).AclSize } as usize;
    // SAFETY: `sid` is a valid SID.
    let extra = size_of::<ACE_HEADER>() + size_of::<u32>() + unsafe { GetLengthSid(sid) } as usize;
    let new_size = (old_size + extra + 3) & !3;
    let mut new_acl = AlignedBuf::new(new_size);
    let new_ptr = new_acl.as_mut_ptr() as *mut ACL;
    // SAFETY: `dacl` is valid; the new ACL buffer holds `new_size` bytes.
    let acl_revision = u32::from(unsafe { (*dacl).AclRevision }).max(ACL_REVISION);
    // SAFETY: as above.
    if unsafe { InitializeAcl(new_ptr, new_size as u32, acl_revision) } == 0 {
        return Err(last_error("init_acl"));
    }
    let mut inserted = mode == Mode::Remove;
    for &ace in &keep {
        // SAFETY: each pointer is an ACE inside `dacl`.
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        if !inserted && u32::from(header.AceFlags) & INHERITED_ACE != 0 {
            add_allowed(new_ptr, acl_revision, flags, sid)?;
            inserted = true;
        }
        // SAFETY: copies one complete ACE into an ACL with room for it.
        if unsafe {
            AddAce(
                new_ptr,
                acl_revision,
                u32::MAX,
                ace,
                u32::from(header.AceSize),
            )
        } == 0
        {
            return Err(last_error("add_ace"));
        }
    }
    if !inserted {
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

fn add_allowed(acl: *mut ACL, revision: u32, flags: u32, sid: PSID) -> Result<(), SandboxError> {
    // SAFETY: the ACL was sized for one more ACE of this SID.
    if unsafe { AddAccessAllowedAceEx(acl, revision, flags, MODIFY, sid) } == 0 {
        return Err(last_error("add_allowed_ace"));
    }
    Ok(())
}

/// The RID of a label ACE's SID.
///
/// # Safety
/// `ace` must point at a valid SYSTEM_MANDATORY_LABEL ACE.
unsafe fn label_rid(ace: *mut core::ffi::c_void) -> u32 {
    use windows_sys::Win32::Security::{GetSidSubAuthority, GetSidSubAuthorityCount};
    let sid = ace_sid(ace);
    let count = *GetSidSubAuthorityCount(sid);
    if count == 0 {
        return u32::MAX;
    }
    *GetSidSubAuthority(sid, u32::from(count) - 1)
}

/// Adds (or removes) a Low `NO_WRITE_UP` label. An object that already has an explicit label
/// other than Low is left alone when adding (the run then can't write it). Removing takes off
/// a Low label only.
fn edit_label(h: HANDLE, mode: Mode, is_dir: bool) -> Result<bool, SandboxError> {
    let sd = read_sd(h, LABEL_SECURITY_INFORMATION)?;
    let psd = sd.as_ptr().cast_mut() as PSECURITY_DESCRIPTOR;
    let mut present = 0;
    let mut defaulted = 0;
    let mut sacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: `psd` is the descriptor just read.
    if unsafe { GetSecurityDescriptorSacl(psd, &mut present, &mut sacl, &mut defaulted) } == 0 {
        return Err(last_error("get_sacl"));
    }
    let mut current: Option<(u32, bool)> = None; // (rid, inherited)
    if present != 0 && !sacl.is_null() {
        // SAFETY: `sacl` points into `sd`.
        for ace in unsafe { aces(sacl)? } {
            // SAFETY: an ACE inside `sacl`.
            let header = unsafe { &*(ace as *const ACE_HEADER) };
            if u32::from(header.AceType) == SYSTEM_MANDATORY_LABEL_ACE_TYPE {
                // SAFETY: a label ACE.
                let rid = unsafe { label_rid(ace) };
                current = Some((rid, u32::from(header.AceFlags) & INHERITED_ACE != 0));
            }
        }
    }
    let low_sid = low_label_sid()?;
    let mut acl_buf = AlignedBuf::new(64);
    let acl = acl_buf.as_mut_ptr() as *mut ACL;
    // SAFETY: a 64-byte buffer is enough for one label ACE.
    if unsafe { InitializeAcl(acl, 64, ACL_REVISION) } == 0 {
        return Err(last_error("init_label_acl"));
    }
    match mode {
        Mode::Add => {
            // An explicit label stays: already Low, or someone else's (then the run can't
            // write there). Only a missing or inherited label is replaced.
            if matches!(current, Some((_, false))) {
                return Ok(false);
            }
            let flags = if is_dir {
                OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
            } else {
                0
            };
            // SAFETY: room for one label ACE; `low_sid` is valid.
            if unsafe {
                AddMandatoryAce(
                    acl,
                    ACL_REVISION,
                    flags,
                    SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
                    low_sid.as_ptr().cast_mut(),
                )
            } == 0
            {
                return Err(last_error("add_label_ace"));
            }
        }
        Mode::Remove => {
            if !matches!(current, Some((rid, _)) if rid == LOW_RID) {
                return Ok(false);
            }
            // An empty SACL under LABEL_SECURITY_INFORMATION removes the label.
        }
    }
    let mut abs = SECURITY_DESCRIPTOR::default();
    let pabs = (&mut abs as *mut SECURITY_DESCRIPTOR).cast::<core::ffi::c_void>();
    // SAFETY: `abs` and `acl_buf` outlive the call.
    unsafe {
        if InitializeSecurityDescriptor(pabs, SECURITY_DESCRIPTOR_REVISION) == 0 {
            return Err(last_error("init_label_sd"));
        }
        if SetSecurityDescriptorSacl(pabs, 1, acl, 0) == 0 {
            return Err(last_error("set_sd_sacl"));
        }
        if SetKernelObjectSecurity(h, LABEL_SECURITY_INFORMATION, pabs) == 0 {
            return Err(last_error("set_object_label"));
        }
    }
    Ok(true)
}

fn low_label_sid() -> Result<AlignedBuf, SandboxError> {
    use windows_sys::Win32::Security::{CreateWellKnownSid, WinLowLabelSid};
    let mut buf = AlignedBuf::new(68);
    let mut size = 68u32;
    // SAFETY: the buffer holds `size` bytes.
    if unsafe {
        CreateWellKnownSid(
            WinLowLabelSid,
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            &mut size,
        )
    } == 0
    {
        return Err(last_error("low_label_sid"));
    }
    Ok(buf)
}

/// Every AppContainer allow ACE for `sid` on one object: `(mask, flags)` pairs. For tests.
#[cfg(test)]
pub(crate) fn container_aces(path: &Path, sid: PSID) -> Result<Vec<(u32, u32)>, SandboxError> {
    let h = open_object(path, Grant::Container(sid))?;
    let sd = read_sd(h.as_raw_handle(), DACL_SECURITY_INFORMATION)?;
    let psd = sd.as_ptr().cast_mut() as PSECURITY_DESCRIPTOR;
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: as in `edit_dacl`.
    if unsafe { GetSecurityDescriptorDacl(psd, &mut present, &mut dacl, &mut defaulted) } == 0 {
        return Err(last_error("get_dacl"));
    }
    if present == 0 || dacl.is_null() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    // SAFETY: `dacl` points into `sd`.
    for ace in unsafe { aces(dacl)? } {
        // SAFETY: ACEs inside `dacl`.
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        if u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE
            // SAFETY: ACCESS_ALLOWED layout.
            && unsafe { EqualSid(ace_sid(ace), sid) } != 0
        {
            // SAFETY: ACCESS_ALLOWED layout.
            let mask = unsafe { *(ace.cast::<u8>().add(size_of::<ACE_HEADER>()) as *const u32) };
            out.push((mask, u32::from(header.AceFlags)));
        }
    }
    Ok(out)
}
