//! Tokens: the restricted low-integrity fallback token, and the per-spawn checks on a child's
//! token.

#![allow(unsafe_code)]

use std::os::windows::io::{AsRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, GetLengthSid, GetSidSubAuthority,
    GetSidSubAuthorityCount, GetTokenInformation, SetTokenInformation, TokenAppContainerSid,
    TokenCapabilities, TokenIntegrityLevel, TokenIsAppContainer, WinBuiltinAdministratorsSid,
    WinLowLabelSid, DISABLE_MAX_PRIVILEGE, LUA_TOKEN, PSID, SID_AND_ATTRIBUTES,
    TOKEN_ADJUST_DEFAULT, TOKEN_APPCONTAINER_INFORMATION, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
    TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows_sys::Win32::System::SystemServices::{SECURITY_MANDATORY_LOW_RID, SE_GROUP_INTEGRITY};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::ffi::{last_error, own, AlignedBuf};
use crate::SandboxError;

/// `SECURITY_MAX_SID_SIZE`.
const MAX_SID: usize = 68;

/// A well-known SID in its own buffer.
fn well_known_sid(kind: i32) -> Result<AlignedBuf, SandboxError> {
    let mut buf = AlignedBuf::new(MAX_SID);
    let mut size = MAX_SID as u32;
    // SAFETY: the buffer holds `size` bytes.
    let ok = unsafe { CreateWellKnownSid(kind, std::ptr::null_mut(), buf.as_mut_ptr(), &mut size) };
    if ok == 0 {
        return Err(last_error("create_well_known_sid"));
    }
    Ok(buf)
}

/// The fallback token: Tamma's own token with every privilege but `SeChangeNotify` removed,
/// Administrators made deny-only, and the integrity level lowered to Low.
///
/// Low integrity stops writes to anything not labelled Low (which is why the run and scratch
/// folders get a Low label in this mode), but it **does not stop reads or the network**, so a
/// run under this token is never verified.
pub(crate) fn restricted_low_token() -> Result<OwnedHandle, SandboxError> {
    let mut own_token: HANDLE = std::ptr::null_mut();
    // SAFETY: the current-process pseudo handle; `own_token` receives a handle we own.
    let ok = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT,
            &mut own_token,
        )
    };
    let own_token = own(if ok == 0 {
        std::ptr::null_mut()
    } else {
        own_token
    })
    .ok_or_else(|| last_error("open_process_token"))?;

    let admins = well_known_sid(WinBuiltinAdministratorsSid)?;
    let disable = [SID_AND_ATTRIBUTES {
        Sid: admins.as_ptr().cast_mut(),
        Attributes: 0,
    }];
    let mut restricted: HANDLE = std::ptr::null_mut();
    // SAFETY: valid token handle and SID array; `restricted` receives a handle we own.
    let ok = unsafe {
        CreateRestrictedToken(
            own_token.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE | LUA_TOKEN,
            disable.len() as u32,
            disable.as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            &mut restricted,
        )
    };
    let restricted = own(if ok == 0 {
        std::ptr::null_mut()
    } else {
        restricted
    })
    .ok_or_else(|| last_error("create_restricted_token"))?;

    let mut low = well_known_sid(WinLowLabelSid)?;
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: low.as_mut_ptr(),
            Attributes: SE_GROUP_INTEGRITY as u32,
        },
    };
    // SAFETY: the label and its SID outlive the call.
    let ok = unsafe {
        SetTokenInformation(
            restricted.as_raw_handle(),
            TokenIntegrityLevel,
            (&label as *const TOKEN_MANDATORY_LABEL).cast(),
            (size_of::<TOKEN_MANDATORY_LABEL>() as u32) + GetLengthSid(low.as_mut_ptr()),
        )
    };
    if ok == 0 {
        return Err(last_error("set_token_integrity"));
    }
    Ok(restricted)
}

/// A child's primary token, opened for query.
#[derive(Debug)]
pub(crate) struct ChildToken(OwnedHandle);

impl ChildToken {
    pub(crate) fn open(process: HANDLE) -> Result<Self, SandboxError> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: a process handle we hold with full access; `token` is ours to close.
        let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
        let token = own(if ok == 0 { std::ptr::null_mut() } else { token })
            .ok_or_else(|| last_error("open_child_token"))?;
        Ok(ChildToken(token))
    }

    fn info(&self, class: TOKEN_INFORMATION_CLASS) -> Result<AlignedBuf, SandboxError> {
        let mut needed = 0u32;
        // SAFETY: size query with a null buffer.
        let ok = unsafe {
            GetTokenInformation(
                self.0.as_raw_handle(),
                class,
                std::ptr::null_mut(),
                0,
                &mut needed,
            )
        };
        if ok == 0 {
            let err = last_error("token_info_size");
            if !matches!(err, SandboxError::Os { code, .. } if code == ERROR_INSUFFICIENT_BUFFER) {
                return Err(err);
            }
        }
        let mut buf = AlignedBuf::new(needed.max(8) as usize);
        let len = buf.len_bytes() as u32;
        // SAFETY: the buffer holds `len` bytes.
        let ok = unsafe {
            GetTokenInformation(
                self.0.as_raw_handle(),
                class,
                buf.as_mut_ptr(),
                len,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(last_error("token_info"));
        }
        Ok(buf)
    }

    /// `TokenIsAppContainer`.
    pub(crate) fn is_app_container(&self) -> Result<bool, SandboxError> {
        let buf = self.info(TokenIsAppContainer)?;
        // SAFETY: the class returns a DWORD.
        Ok(unsafe { *(buf.as_ptr() as *const u32) } != 0)
    }

    /// `TokenAppContainerSid`, passed to `check` while the buffer is alive.
    pub(crate) fn app_container_sid_is(
        &self,
        check: impl FnOnce(PSID) -> bool,
    ) -> Result<bool, SandboxError> {
        let buf = self.info(TokenAppContainerSid)?;
        // SAFETY: the class returns a TOKEN_APPCONTAINER_INFORMATION whose SID points into
        // `buf`.
        let sid =
            unsafe { (*(buf.as_ptr() as *const TOKEN_APPCONTAINER_INFORMATION)).TokenAppContainer };
        Ok(check(sid))
    }

    /// `TokenCapabilities`: how many capability SIDs the token carries.
    pub(crate) fn capability_count(&self) -> Result<u32, SandboxError> {
        let buf = self.info(TokenCapabilities)?;
        // SAFETY: the class returns a TOKEN_GROUPS.
        Ok(unsafe { (*(buf.as_ptr() as *const TOKEN_GROUPS)).GroupCount })
    }

    /// The RID of `TokenIntegrityLevel` (`0x1000` is Low).
    pub(crate) fn integrity_rid(&self) -> Result<u32, SandboxError> {
        let buf = self.info(TokenIntegrityLevel)?;
        // SAFETY: the class returns a TOKEN_MANDATORY_LABEL whose SID points into `buf`; a
        // label SID has exactly one sub-authority.
        unsafe {
            let sid = (*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL)).Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                return Err(SandboxError::CheckFailed("integrity_sid"));
            }
            Ok(*GetSidSubAuthority(sid, u32::from(count) - 1))
        }
    }
}

/// `SECURITY_MANDATORY_LOW_RID` as a u32.
pub(crate) const LOW_RID: u32 = SECURITY_MANDATORY_LOW_RID as u32;
