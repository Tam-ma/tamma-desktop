//! The per-spawn check on a child's token.

#![allow(unsafe_code)]

use std::os::windows::io::{AsRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenAppContainerSid, TokenCapabilities, TokenIsAppContainer, PSID,
    TOKEN_APPCONTAINER_INFORMATION, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::OpenProcessToken;

use super::ffi::{last_error, own, AlignedBuf, OsError};

/// A child's primary token, opened for query.
#[derive(Debug)]
pub(crate) struct ChildToken(OwnedHandle);

impl ChildToken {
    pub(crate) fn open(process: HANDLE) -> Result<Self, OsError> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: a process handle we hold with full access; `token` is ours to close.
        let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
        let token = own(if ok == 0 { std::ptr::null_mut() } else { token })
            .ok_or_else(|| last_error("open_child_token"))?;
        Ok(ChildToken(token))
    }

    fn info(&self, class: TOKEN_INFORMATION_CLASS) -> Result<AlignedBuf, OsError> {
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
            if err.code != ERROR_INSUFFICIENT_BUFFER {
                return Err(err);
            }
        }
        let mut buf = AlignedBuf::new((needed as usize).max(size_of::<TOKEN_GROUPS>()));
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
    pub(crate) fn is_app_container(&self) -> Result<bool, OsError> {
        let buf = self.info(TokenIsAppContainer)?;
        // SAFETY: the class returns a DWORD.
        Ok(unsafe { *(buf.as_ptr() as *const u32) } != 0)
    }

    /// `TokenAppContainerSid`, passed to `check` while the buffer is alive.
    pub(crate) fn app_container_sid_is(
        &self,
        check: impl FnOnce(PSID) -> bool,
    ) -> Result<bool, OsError> {
        let buf = self.info(TokenAppContainerSid)?;
        // SAFETY: the class returns a TOKEN_APPCONTAINER_INFORMATION whose SID points into `buf`.
        let sid =
            unsafe { (*(buf.as_ptr() as *const TOKEN_APPCONTAINER_INFORMATION)).TokenAppContainer };
        Ok(check(sid))
    }

    /// `TokenCapabilities`: how many capability SIDs the token carries.
    pub(crate) fn capability_count(&self) -> Result<u32, OsError> {
        let buf = self.info(TokenCapabilities)?;
        // SAFETY: the class returns a TOKEN_GROUPS.
        Ok(unsafe { (*(buf.as_ptr() as *const TOKEN_GROUPS)).GroupCount })
    }
}
