//! The run's grants on its run and scratch folders, and their removal.
//!
//! Exactly what is granted, all for the run's AppContainer SID only:
//!
//! - **Allow** `FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE` on
//!   everything in the run and scratch folders. Folders pass it on with
//!   `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`, so new files inherit it. Never `WRITE_DAC`,
//!   `WRITE_OWNER` or `FILE_DELETE_CHILD` (without that right a child can only be deleted
//!   through its own `DELETE`).
//! - **Pinned folders** (the two roots and every folder that holds a deny zone) get the allow
//!   *without* `DELETE` for themselves, and the full allow as `INHERIT_ONLY` for their
//!   children. So a deny zone can't be moved away by renaming one of its folders.
//! - **Deny** `FILE_WRITE_DATA | FILE_APPEND_DATA | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES | DELETE
//!   | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER` on everything in a *deny zone* (the policy's
//!   `deny_write`, which holds the run's `.git`, and the folder with the probe's copy): explicit,
//!   before any allow, inheritable on folders. Reads stay allowed there.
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
//! - opens every object with `FILE_FLAG_OPEN_REPARSE_POINT`, never edits or enters a reparse
//!   point, and checks each handle's final path (`GetFinalPathNameByHandleW`) is inside the root,
//!   so a link anywhere on the way can't lead a grant out;
//! - when granting, marks a folder only after everything under it is done (post-order), so a
//!   marked root means a complete grant, and skips files with more than one hard link (the same
//!   file is reachable from outside the run, for example a package store);
//! - treats everything under a deny zone as in the zone, and fails closed on a name it can't
//!   compare;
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
    INHERITED_ACE, INHERIT_ONLY_ACE, OBJECT_INHERIT_ACE, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_DESCRIPTOR, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED,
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

use super::ffi::{final_path, last_error, own, wide_z, AlignedBuf, OsError};
use crate::winplan::{fold_path, is_within};

/// What the run's container may do in its run and scratch folders.
pub(crate) const ALLOW: u32 =
    FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE;

/// What it may do on a pinned folder itself: everything but delete or rename it.
pub(crate) const ALLOW_PINNED: u32 = ALLOW & !DELETE;

/// What it may not do in a deny zone.
pub(crate) const DENY: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | DELETE
    | FILE_DELETE_CHILD
    | WRITE_DAC
    | WRITE_OWNER;

const INHERIT: u32 = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;

/// Counts from one walk (no paths).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WalkStats {
    pub changed: u64,
    pub unchanged: u64,
    pub skipped_links: u64,
    pub skipped_hard_links: u64,
}

/// Where the deny zones are and which folders are pinned. All folded
/// ([`crate::winplan::fold_path`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct Plan {
    pub zones: Vec<String>,
    pub pinned: Vec<String>,
}

impl Plan {
    /// Pins the roots and every folder from a root down to each zone's parent.
    pub(crate) fn new(roots: &[&Path], zones: &[PathBuf]) -> Result<Self, OsError> {
        let fold = |p: &Path| -> Result<String, OsError> {
            p.to_str()
                .and_then(fold_path)
                .ok_or(OsError::new("plan_path_shape"))
        };
        let roots: Vec<String> = roots.iter().map(|r| fold(r)).collect::<Result<_, _>>()?;
        let zones: Vec<String> = zones.iter().map(|z| fold(z)).collect::<Result<_, _>>()?;
        let mut pinned = roots.clone();
        for z in &zones {
            let Some(root) = roots.iter().find(|r| is_within(z, r)) else {
                continue;
            };
            let mut at = z.as_str();
            while let Some(i) = at.rfind('\\') {
                at = &at[..i];
                if at.len() < root.len() {
                    break;
                }
                pinned.push(at.to_string());
            }
        }
        pinned.sort();
        pinned.dedup();
        Ok(Plan { zones, pinned })
    }

    /// Our ACEs an object at the top of a walk should carry after a grant.
    pub(crate) fn expect(&self, path: &Path, is_dir: bool) -> Result<Vec<Seen>, OsError> {
        let f = path
            .to_str()
            .and_then(fold_path)
            .ok_or(OsError::new("plan_path_shape"))?;
        Ok(wanted(self.in_zone(&f), is_dir, self.is_pinned(&f)))
    }

    fn in_zone(&self, folded: &str) -> bool {
        self.zones.iter().any(|z| is_within(folded, z))
    }

    fn is_pinned(&self, folded: &str) -> bool {
        self.pinned.iter().any(|p| p == folded)
    }
}

/// The explicit ACEs of ours an object should carry, in order.
pub(crate) fn wanted(zone: bool, is_dir: bool, pinned: bool) -> Vec<Seen> {
    let flags = if is_dir { INHERIT } else { 0 };
    let mut v = Vec::new();
    if zone {
        v.push((ACCESS_DENIED_ACE_TYPE, flags, DENY));
    }
    if pinned && is_dir {
        v.push((ACCESS_ALLOWED_ACE_TYPE, 0, ALLOW_PINNED));
        v.push((ACCESS_ALLOWED_ACE_TYPE, INHERIT | INHERIT_ONLY_ACE, ALLOW));
    } else {
        v.push((ACCESS_ALLOWED_ACE_TYPE, flags, ALLOW));
    }
    v
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Add,
    Remove,
}

/// Adds the grant to `root` and everything under it. On error, removes it again.
pub(crate) fn apply(root: &Path, sid: PSID, plan: &Plan) -> Result<WalkStats, OsError> {
    match walk(root, sid, plan, Mode::Add) {
        Ok(stats) => Ok(stats),
        Err(e) => {
            let _ = walk(root, sid, plan, Mode::Remove);
            Err(e)
        }
    }
}

/// Adds the grant to a deny zone and everything under it, without a rollback: removing our ACEs
/// from a zone would leave it to the allow its folder passes on. The caller fails closed instead.
pub(crate) fn mark_zone(zone: &Path, sid: PSID, plan: &Plan) -> Result<WalkStats, OsError> {
    walk(zone, sid, plan, Mode::Add)
}

/// Removes every ACE for `sid` from `root` and everything under it. Keeps going past single
/// failures and returns the first error at the end.
pub(crate) fn revoke(root: &Path, sid: PSID) -> Result<WalkStats, OsError> {
    walk(root, sid, &Plan::default(), Mode::Remove)
}

/// One entry of the walk's stack.
enum Step {
    /// Visit this path. `in_zone`: an ancestor is a deny zone.
    Visit(PathBuf, bool),
    /// Every child of this folder is done: mark the folder itself.
    Mark(PathBuf, bool),
}

fn walk(root: &Path, sid: PSID, plan: &Plan, mode: Mode) -> Result<WalkStats, OsError> {
    let mut stats = WalkStats::default();
    let mut first_err: Option<OsError> = None;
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
    let root_folded = {
        let h = open_object(root, false)?;
        final_path(h.as_raw_handle())?
            .to_str()
            .and_then(fold_path)
            .ok_or(OsError::new("root_path_shape"))?
    };
    let mut stack = vec![Step::Visit(root.to_path_buf(), false)];
    while let Some(step) = stack.pop() {
        let (path, parent_zone, mark) = match step {
            Step::Visit(p, z) => (p, z, false),
            Step::Mark(p, z) => (p, z, true),
        };
        let opened = match open_object(&path, true) {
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
        // Where this handle really is: a folder swapped for a link on the way leads elsewhere.
        let folded = match final_path(opened.as_raw_handle())
            .ok()
            .and_then(|p| p.to_str().and_then(fold_path))
        {
            Some(f) if is_within(&f, &root_folded) => f,
            Some(_) => {
                if mode == Mode::Add {
                    return Err(OsError::new("walk_left_root"));
                }
                stats.skipped_links += 1;
                continue;
            }
            None => {
                fail!(OsError::new("walk_path_shape"));
                continue;
            }
        };
        let is_dir = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        let zone = parent_zone || plan.in_zone(&folded);
        if mode == Mode::Add && !is_dir && info.nNumberOfLinks > 1 {
            stats.skipped_hard_links += 1;
            continue;
        }
        // Add mode marks folders after their children (post-order); files and Remove mode now.
        if mode == Mode::Add && is_dir && !mark {
            drop(opened);
            stack.push(Step::Mark(path.clone(), parent_zone));
            push_children(&path, zone, &mut stack).map_err(OsError::from)?;
            continue;
        }
        let want = match mode {
            Mode::Add => Some(wanted(zone, is_dir, plan.is_pinned(&folded))),
            Mode::Remove => None,
        };
        match edit_dacl(opened.as_raw_handle(), sid, want.as_deref()) {
            Ok(true) => stats.changed += 1,
            Ok(false) => stats.unchanged += 1,
            Err(e) => fail!(e),
        }
        drop(opened);
        if mode == Mode::Remove && is_dir {
            if let Err(e) = push_children(&path, zone, &mut stack) {
                fail!(e.into());
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(stats),
    }
}

/// `read_dir` lists names only; each child is opened again without following links.
fn push_children(dir: &Path, zone: bool, stack: &mut Vec<Step>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        stack.push(Step::Visit(entry?.path(), zone));
    }
    Ok(())
}

/// Opens an object itself (never a link's target). `write_dac` only when its DACL will change.
pub(crate) fn open_object(path: &Path, write_dac: bool) -> Result<OwnedHandle, OsError> {
    let name = wide_z(path.as_os_str())?;
    let access = READ_CONTROL | FILE_READ_ATTRIBUTES | if write_dac { WRITE_DAC } else { 0 };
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

/// Our ACEs on one object, in order. Opens it for reading only.
pub(crate) fn our_aces(path: &Path, sid: PSID) -> Result<Vec<Seen>, OsError> {
    let h = open_object(path, false)?;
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

/// Rewrites the DACL so our explicit ACEs are exactly `want` (`None`: none at all). Our deny
/// ACEs go first, before every allow; our allow ACEs go after the other explicit ACEs and
/// before the inherited ones (canonical order). Returns whether anything changed.
fn edit_dacl(h: HANDLE, sid: PSID, want: Option<&[Seen]>) -> Result<bool, OsError> {
    let (_sd, dacl, control) = dacl_of(h)?;
    if dacl.is_null() {
        // A NULL DACL already allows everyone; adding an ACE would restrict it. Leave it.
        return Ok(false);
    }
    // SAFETY: `dacl` points into `_sd`, alive for this scope.
    let list = unsafe { aces(dacl)? };
    let mut keep = Vec::with_capacity(list.len());
    let mut seen = Vec::new();
    // Index of our first deny and of the first allow ACE of anyone.
    let (mut our_deny_at, mut first_allow_at) = (None, None);
    for (i, &ace) in list.iter().enumerate() {
        // SAFETY: an ACE inside `dacl`.
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        if u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE && first_allow_at.is_none() {
            first_allow_at = Some(i);
        }
        // SAFETY: as above.
        match unsafe { ours(ace, sid) } {
            Some(s) => {
                if s.0 == ACCESS_DENIED_ACE_TYPE && our_deny_at.is_none() {
                    our_deny_at = Some(i);
                }
                seen.push(s);
            }
            None => keep.push(ace),
        }
    }
    let target = want.unwrap_or(&[]);
    let deny_first = match (our_deny_at, first_allow_at) {
        (Some(d), Some(a)) => d < a,
        _ => true,
    };
    if seen == target && deny_first {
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
    let new_size = (old_size + target.len() * per_ace + 3) & !3;
    if new_size > usize::from(u16::MAX) {
        return Err(OsError::new("acl_too_large"));
    }
    let mut new_acl = AlignedBuf::new(new_size);
    let new_ptr = new_acl.as_mut_ptr() as *mut ACL;
    // SAFETY: the buffer holds `new_size` bytes.
    if unsafe { InitializeAcl(new_ptr, new_size as u32, acl_revision) } == 0 {
        return Err(last_error("init_acl"));
    }
    for &(kind, flags, mask) in target.iter().filter(|s| s.0 == ACCESS_DENIED_ACE_TYPE) {
        add_ours(new_ptr, acl_revision, kind, flags, mask, sid)?;
    }
    let allows: Vec<Seen> = target
        .iter()
        .copied()
        .filter(|s| s.0 == ACCESS_ALLOWED_ACE_TYPE)
        .collect();
    let mut allows_added = allows.is_empty();
    for &ace in &keep {
        // SAFETY: an ACE inside `dacl`.
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        if !allows_added && u32::from(header.AceFlags) & INHERITED_ACE != 0 {
            for &(kind, flags, mask) in &allows {
                add_ours(new_ptr, acl_revision, kind, flags, mask, sid)?;
            }
            allows_added = true;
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
    if !allows_added {
        for &(kind, flags, mask) in &allows {
            add_ours(new_ptr, acl_revision, kind, flags, mask, sid)?;
        }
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

fn add_ours(
    acl: *mut ACL,
    revision: u32,
    kind: u32,
    flags: u32,
    mask: u32,
    sid: PSID,
) -> Result<(), OsError> {
    // SAFETY: the ACL was sized for our ACEs.
    let ok = unsafe {
        if kind == ACCESS_DENIED_ACE_TYPE {
            AddAccessDeniedAceEx(acl, revision, flags, mask, sid)
        } else {
            AddAccessAllowedAceEx(acl, revision, flags, mask, sid)
        }
    };
    if ok == 0 {
        return Err(last_error("add_our_ace"));
    }
    Ok(())
}
