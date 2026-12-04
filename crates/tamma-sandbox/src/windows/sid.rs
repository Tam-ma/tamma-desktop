//! The AppContainer identity of one run: its name and SID.

#![allow(unsafe_code)]

use std::ffi::OsStr;

use windows_sys::Win32::Security::FreeSid;
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{EqualSid, PSID};

use super::ffi::{wide_z, OsError};

/// `HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)`.
const HRESULT_ALREADY_EXISTS: i32 = 0x8007_00B7_u32 as i32;

/// How the AppContainer SID comes to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileMode {
    /// `CreateAppContainerProfile` (the product path). Windows records the profile in the
    /// user's registry hive and makes its `Packages` folder. The profile stays while the run's
    /// commands may still be running; [`super::revoke_run`] deletes it with
    /// `DeleteAppContainerProfile` when the run ends.
    Registered,
    /// `DeriveAppContainerSidFromAppContainerName` only: the same SID, computed from the name,
    /// with nothing written to the registry. Enough to find or remove a run's ACEs, but
    /// `CreateProcess` refuses a container with no registered profile (`ERROR_FILE_NOT_FOUND`),
    /// so a backend in this mode never spawns: its self-test fails, closed.
    Derived,
}

/// An AppContainer SID, freed on drop. Only a [`ContainerSid::for_cleanup`] value in
/// `Registered` mode also deletes the profile: a spawn never deletes it, because other spawns of
/// the same run may still be using it.
#[derive(Debug)]
pub(crate) struct ContainerSid {
    sid: PSID,
    name: Vec<u16>,
    delete_profile: bool,
}

// SAFETY: the SID is an immutable heap block owned by this value; nothing else frees it.
unsafe impl Send for ContainerSid {}
// SAFETY: read-only after construction.
unsafe impl Sync for ContainerSid {}

impl ContainerSid {
    pub(crate) fn open(name: &str, mode: ProfileMode) -> Result<Self, OsError> {
        let name_w = wide_z(OsStr::new(name))?;
        let mut sid: PSID = std::ptr::null_mut();
        if mode == ProfileMode::Registered {
            let display = wide_z(OsStr::new("Tamma run sandbox"))?;
            let description = wide_z(OsStr::new("Tamma Desktop agent command sandbox"))?;
            // SAFETY: valid NUL-terminated strings; no capabilities; `sid` receives an
            // allocation we free with `FreeSid`.
            let hr = unsafe {
                CreateAppContainerProfile(
                    name_w.as_ptr(),
                    display.as_ptr(),
                    description.as_ptr(),
                    std::ptr::null(),
                    0,
                    &mut sid,
                )
            };
            // ALREADY_EXISTS: another spawn of this run (or one a crash left behind) made it.
            if hr < 0 && hr != HRESULT_ALREADY_EXISTS {
                return Err(OsError {
                    op: "create_appcontainer_profile",
                    code: hr as u32,
                });
            }
        }
        if sid.is_null() {
            // SAFETY: as above; the derived SID is freed with `FreeSid`.
            let hr =
                unsafe { DeriveAppContainerSidFromAppContainerName(name_w.as_ptr(), &mut sid) };
            if hr < 0 || sid.is_null() {
                return Err(OsError {
                    op: "derive_appcontainer_sid",
                    code: hr as u32,
                });
            }
        }
        Ok(ContainerSid {
            sid,
            name: name_w,
            delete_profile: false,
        })
    }

    /// The SID of a run that may have been left behind, without creating anything: derived
    /// from the name, and (in `Registered` mode) its profile deleted on drop.
    pub(crate) fn for_cleanup(name: &str, mode: ProfileMode) -> Result<Self, OsError> {
        let mut sid = Self::open(name, ProfileMode::Derived)?;
        sid.delete_profile = mode == ProfileMode::Registered;
        Ok(sid)
    }

    pub(crate) fn psid(&self) -> PSID {
        self.sid
    }

    pub(crate) fn equals(&self, other: PSID) -> bool {
        // SAFETY: both are valid SIDs for the duration of the call.
        !other.is_null() && unsafe { EqualSid(self.sid, other) } != 0
    }
}

impl ProfileMode {
    /// The launcher argument.
    pub fn code(self) -> &'static str {
        match self {
            ProfileMode::Registered => "registered",
            ProfileMode::Derived => "derived",
        }
    }

    pub(crate) fn from_code(code: &str) -> Option<Self> {
        match code {
            "registered" => Some(ProfileMode::Registered),
            "derived" => Some(ProfileMode::Derived),
            _ => None,
        }
    }
}

impl Drop for ContainerSid {
    fn drop(&mut self) {
        if self.delete_profile {
            // SAFETY: NUL-terminated name. Failure leaves an empty profile behind, which the
            // next cleanup of the same run deletes.
            unsafe { DeleteAppContainerProfile(self.name.as_ptr()) };
        }
        // SAFETY: allocated by the userenv call above and freed exactly once here.
        unsafe { FreeSid(self.sid) };
    }
}
