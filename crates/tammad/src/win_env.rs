//! Audited Win32 shim for the live tool `PATH` ([`crate::tool_path`]): reads the environment
//! Windows keeps in the registry, and hears when it changes.
//!
//! - [`SystemRegistry`] reads `HKCU\Environment` and
//!   `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`, read-only, without
//!   expanding (`%VARS%` are expanded by [`tamma_core::tool_path::registry_path`]).
//! - [`SystemApps`] lists the programs Windows shows as installed (the `Uninstall` keys in
//!   `HKCU` and `HKLM`, and `WOW6432Node`), read-only: only each one's `DisplayName`,
//!   `InstallLocation` and `DisplayIcon`.
//! - [`listen_for_environment_changes`] keeps a hidden top-level window (message-only windows
//!   don't get broadcasts) on its own thread and reports each `WM_SETTINGCHANGE` whose `lParam`
//!   is `"Environment"`: what installers, `setx` and the System settings send after changing
//!   `Path`.
//!
//! One of the modules in `tammad` that use `unsafe` (with `ipc::win_peer` and
//! `win_short_path`): every other module inherits `#![deny(unsafe_code)]` from the crate root.

#![allow(unsafe_code)]

use std::sync::mpsc::Sender;

use tamma_core::tool_path::{AppRegistry, EnvRegistry, EnvScope, InstalledApp, RegValue};
use windows_sys::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_SUCCESS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    RegisterClassW, SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA, MSG, WM_SETTINGCHANGE,
    WNDCLASSW, WS_OVERLAPPED,
};

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The environment in the registry, read-only.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRegistry;

impl EnvRegistry for SystemRegistry {
    fn get(&self, scope: EnvScope, name: &str) -> Option<RegValue> {
        let (root, subkey) = match scope {
            EnvScope::User => (HKEY_CURRENT_USER, "Environment"),
            EnvScope::System => (
                HKEY_LOCAL_MACHINE,
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
            ),
        };
        read_string(root, subkey, name)
    }
}

/// The string value `name` of `root\subkey`, raw (`REG_EXPAND_SZ` is not expanded), or `None`.
fn read_string(root: HKEY, subkey: &str, name: &str) -> Option<RegValue> {
    if name.is_empty() || name.contains('\0') || subkey.contains('\0') {
        return None;
    }
    let (subkey, value) = (wide_z(subkey), wide_z(name));
    // The raw string and its type: `REG_EXPAND_SZ` is expanded by the caller.
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    // The value may grow between the two calls (an installer writing it): ask again.
    for _ in 0..4 {
        let mut kind = 0u32;
        let mut needed = 0u32;
        // SAFETY: `subkey` and `value` are NUL-terminated UTF-16 strings that outlive the
        // call; a null data pointer only asks for the size (in bytes) and the type.
        let rc = unsafe {
            RegGetValueW(
                root,
                subkey.as_ptr(),
                value.as_ptr(),
                flags,
                &mut kind,
                std::ptr::null_mut(),
                &mut needed,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        // Room for the value and its terminator; a `Path` is far smaller than this cap.
        let units = (needed as usize).div_ceil(2) + 1;
        if units > 1 << 20 {
            return None;
        }
        let mut buf = vec![0u16; units];
        let mut len = u32::try_from(units * 2).ok()?;
        // SAFETY: `buf` holds `len` bytes and `len` is passed as its size; Windows writes at
        // most that many and sets `len` to the bytes written.
        let rc = unsafe {
            RegGetValueW(
                root,
                subkey.as_ptr(),
                value.as_ptr(),
                flags,
                &mut kind,
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if rc == ERROR_MORE_DATA {
            continue;
        }
        if rc != ERROR_SUCCESS {
            return None;
        }
        buf.truncate((len as usize / 2).min(buf.len()));
        while buf.last() == Some(&0) {
            buf.pop();
        }
        // A NUL inside would cut the value short (and can't go in an environment).
        if buf.contains(&0) {
            return None;
        }
        return Some(RegValue {
            value: String::from_utf16_lossy(&buf),
            expand: kind == REG_EXPAND_SZ,
        });
    }
    None
}

/// The `Uninstall` keys Windows lists installed programs under.
const UNINSTALL_KEYS: [(HKEY, &str); 3] = [
    (
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        HKEY_LOCAL_MACHINE,
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        HKEY_LOCAL_MACHINE,
        r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
];

/// At most this many programs are read from each key.
const MAX_UNINSTALL_ENTRIES: u32 = 4096;

/// The programs Windows lists as installed, read-only.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemApps;

impl AppRegistry for SystemApps {
    fn installed(&self) -> Vec<InstalledApp> {
        let mut apps = Vec::new();
        for (root, key) in UNINSTALL_KEYS {
            for sub in subkeys(root, key) {
                let entry = format!(r"{key}\{sub}");
                let Some(name) = read_string(root, &entry, "DisplayName") else {
                    continue;
                };
                let expanded = |v: RegValue| {
                    if v.expand {
                        tamma_core::tool_path::expand_env_strings(&v.value, &|n| {
                            std::env::var(n).ok()
                        })
                    } else {
                        v.value
                    }
                };
                let location = read_string(root, &entry, "InstallLocation")
                    .map(expanded)
                    .map(|v| v.trim().trim_matches('"').to_owned())
                    .filter(|v| !v.is_empty())
                    .map(std::path::PathBuf::from);
                // `"C:\…\App.exe",0`: the program, without its icon number.
                let icon = || {
                    let raw = expanded(read_string(root, &entry, "DisplayIcon")?);
                    let raw = raw.trim();
                    let program = match raw.strip_prefix('"') {
                        Some(rest) => rest.split('"').next()?,
                        None => raw.rsplit_once(',').map_or(raw, |(p, _)| p),
                    };
                    std::path::Path::new(program.trim())
                        .parent()
                        .map(std::path::Path::to_path_buf)
                };
                if let Some(folder) = location.or_else(icon) {
                    apps.push(InstalledApp {
                        name: name.value,
                        folder,
                    });
                }
            }
        }
        apps
    }
}

/// The names of the keys under `root\key` (at most [`MAX_UNINSTALL_ENTRIES`]).
fn subkeys(root: HKEY, key: &str) -> Vec<String> {
    let path = wide_z(key);
    let mut handle: HKEY = std::ptr::null_mut();
    // SAFETY: `path` is a NUL-terminated UTF-16 string that outlives the call, and `handle`
    // receives the opened key, closed below.
    let rc = unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut handle) };
    if rc != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut names = Vec::new();
    for index in 0..MAX_UNINSTALL_ENTRIES {
        // A key name is at most 255 characters.
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` UTF-16 units and `len` is passed as its size; the class and
        // time are not asked for (null).
        let rc = unsafe {
            RegEnumKeyExW(
                handle,
                index,
                buf.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if rc != ERROR_SUCCESS {
            // `ERROR_NO_MORE_ITEMS`, or a key that changed meanwhile: stop.
            break;
        }
        let len = (len as usize).min(buf.len());
        names.push(String::from_utf16_lossy(&buf[..len]));
    }
    // SAFETY: `handle` was opened above and is closed once.
    unsafe { RegCloseKey(handle) };
    names
}

/// Whether a `WM_SETTINGCHANGE` is about the environment (`lParam` names `"Environment"`).
pub fn names_environment(area: Option<&str>) -> bool {
    area.is_some_and(|a| a.eq_ignore_ascii_case("Environment"))
}

/// The string a `WM_SETTINGCHANGE` names, when it names one (at most 256 characters).
///
/// # Safety
///
/// `lparam` is 0 or points at a NUL-terminated UTF-16 string, as `WM_SETTINGCHANGE` gives.
unsafe fn setting_area(lparam: LPARAM) -> Option<String> {
    if lparam == 0 {
        return None;
    }
    let ptr = lparam as *const u16;
    let mut len = 0usize;
    // SAFETY: the caller's contract: readable up to and including the NUL.
    while len < 256 && unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    if len == 256 {
        return None;
    }
    // SAFETY: the `len` units before the NUL were just read.
    Some(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(ptr, len)
    }))
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Windows gives `WM_SETTINGCHANGE` a 0 or string `lParam`.
    if msg == WM_SETTINGCHANGE && names_environment(unsafe { setting_area(lparam) }.as_deref()) {
        // SAFETY: the window's user data is 0 or the `Sender` leaked for this window below,
        // which lives as long as the process.
        let sender = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Sender<()>;
        if let Some(sender) = unsafe { sender.as_ref() } {
            let _ = sender.send(());
        }
    }
    // SAFETY: the arguments are the ones this window was given.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Starts a thread with a hidden window that sends to `changed` on each `WM_SETTINGCHANGE`
/// for the environment, for the life of the process. Returns the window's handle (as a
/// number), which tests send a message to.
pub fn listen_for_environment_changes(changed: Sender<()>) -> std::io::Result<isize> {
    let (ready, started) = std::sync::mpsc::channel::<std::io::Result<isize>>();
    std::thread::Builder::new()
        .name("tool-path-settings".into())
        .spawn(move || {
            let class = wide_z("TammaToolPathSettings");
            // SAFETY: a null name asks for this program's own module handle.
            let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
            let wc = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            // SAFETY: `wc` and the class name outlive the call. A second listener finds the
            // class already registered (0 here), with the same window procedure.
            unsafe { RegisterClassW(&wc) };
            // SAFETY: the class is registered and the strings outlive the call. A top-level
            // window that is never shown: broadcasts reach it, the person never sees it.
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    class.as_ptr(),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                )
            };
            if hwnd.is_null() {
                let _ = ready.send(Err(std::io::Error::last_os_error()));
                return;
            }
            // Lives as long as the window, which lives as long as the process.
            let sender = Box::into_raw(Box::new(changed));
            // SAFETY: `hwnd` is this thread's window; the pointer stays valid (leaked above).
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, sender as isize) };
            let _ = ready.send(Ok(hwnd as isize));
            let mut msg = MSG::default();
            // SAFETY: `msg` is a valid MSG to fill; the loop ends when the thread's queue does.
            while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                // SAFETY: `msg` was filled by GetMessageW.
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })?;
    started
        .recv()
        .map_err(|_| std::io::Error::other("the settings listener did not start"))?
}

/// Sends `WM_SETTINGCHANGE` naming `area` to the window `hwnd` and waits for it to be handled:
/// what Windows does after an installer changes `Path`, to this window only.
pub fn send_setting_change(hwnd: isize, area: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
    let area = wide_z(area);
    // SAFETY: `area` is NUL-terminated and outlives the call, which returns once the window
    // has handled the message.
    unsafe { SendMessageW(hwnd as HWND, WM_SETTINGCHANGE, 0, area.as_ptr() as LPARAM) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_environment_changes_count() {
        assert!(names_environment(Some("Environment")));
        assert!(names_environment(Some("environment")));
        assert!(!names_environment(Some("intl")));
        assert!(!names_environment(Some("Policy")));
        assert!(!names_environment(None));
    }

    #[test]
    fn the_hidden_window_reports_environment_changes_only() {
        let (send, recv) = std::sync::mpsc::channel();
        let hwnd = listen_for_environment_changes(send).unwrap();
        send_setting_change(hwnd, "intl");
        assert!(recv.try_recv().is_err());
        send_setting_change(hwnd, "Environment");
        recv.recv_timeout(std::time::Duration::from_secs(5))
            .expect("the change was reported");
    }

    #[test]
    fn installed_programs_read() {
        // Read-only: whatever is installed, each entry has a name and an absolute folder.
        for app in SystemApps.installed() {
            assert!(!app.name.is_empty());
            assert!(!app.folder.as_os_str().is_empty(), "{}", app.name);
        }
    }

    #[test]
    fn the_registry_path_reads() {
        // Read-only: the machine's Path is always set.
        let path = SystemRegistry.get(EnvScope::System, "Path").unwrap();
        assert!(!path.value.is_empty());
        assert_eq!(
            SystemRegistry.get(EnvScope::User, "TAMMA_NO_SUCH_VARIABLE"),
            None
        );
    }
}
