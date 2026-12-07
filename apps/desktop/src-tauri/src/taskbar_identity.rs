//! How the Windows taskbar identifies and draws Tamma's window. Does nothing on other platforms.
//!
//! **App ID.** The installers give Tamma's Start menu and desktop shortcuts the AppUserModelID
//! `bundle identifier` (Tauri's NSIS template does it; our MSI action does it for the MSI's).
//! Tauri never sets one for the process, so the process only had it when started from such a
//! shortcut. Restarted by the updater, opened by a deep link or from Explorer it had an ID
//! derived from the exe path instead. The taskbar then put it in a group of its own, and with
//! pins it could pick the icon of whichever shortcut it matched. Setting the ID explicitly
//! before any window exists makes every launch one app on the taskbar, the same app the
//! shortcuts and the notifications (`app_id`) name.
//!
//! **Window icons.** Tauri sets only the window's small icon (`WM_SETICON`, `ICON_SMALL`). The
//! big one, which Alt+Tab and the taskbar button draw from, fell back to whatever the shell had
//! cached for the exe. [`set_window_icons`] sets both from the exe's own icon resource
//! (`icons/icon.ico`, checked by CI), at the sizes Windows asks for at the window's DPI.
//!
//! **Shell icon cache.** The first time each app version runs, [`refresh_shell_icons_once`]
//! tells Explorer to drop its cached icons (`SHChangeNotify(SHCNE_ASSOCCHANGED)`), as the
//! person, without elevation. The NSIS installer does this itself; this also covers the MSI and
//! any other way the exe was replaced in place.

/// Make `id` (the bundle identifier) this process's AppUserModelID. Call it before any window
/// is created.
pub fn set_app_user_model_id(id: &str) {
    #[cfg(windows)]
    if let Err(code) = win::set_app_user_model_id(id) {
        eprintln!("could not set the Windows app ID (HRESULT {code:#x})");
    }
    #[cfg(not(windows))]
    let _ = id;
}

/// Give the window the app icon as both its big (taskbar, Alt+Tab) and small (title bar) icon.
pub fn set_window_icons<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    #[cfg(windows)]
    match window.hwnd() {
        Ok(hwnd) => win::set_window_icons(hwnd.0),
        Err(e) => eprintln!("could not set the window icons: {e}"),
    }
    #[cfg(not(windows))]
    let _ = window;
}

/// Release the icons [`set_window_icons`] loaded, once the window is gone.
pub fn release_window_icons() {
    #[cfg(windows)]
    win::release_window_icons();
}

/// The marker file in the app's config folder that records the last version that refreshed
/// the shell's icons.
#[cfg(any(windows, test))]
const SHELL_ICONS_MARKER: &str = "shell-icons-version";

/// Whether this version still has to refresh the shell's icons, given the marker's contents.
#[cfg(any(windows, test))]
fn needs_shell_refresh(saved: Option<&str>, version: &str) -> bool {
    saved.map(str::trim) != Some(version)
}

/// On Windows, the first time `version` runs, tell the shell its cached icons changed, then
/// record `version` in `config_dir`. In the background, so startup never waits on Explorer.
pub fn refresh_shell_icons_once(config_dir: Option<std::path::PathBuf>, version: String) {
    #[cfg(windows)]
    if let Some(dir) = config_dir {
        refresh_icons(dir, version, win::notify_icons_changed);
    }
    #[cfg(not(windows))]
    let _ = (config_dir, version);
}

#[cfg(any(windows, test))]
fn refresh_icons(
    dir: std::path::PathBuf,
    version: String,
    notify: impl FnOnce() + Send + 'static,
) -> Option<std::thread::JoinHandle<()>> {
    let marker = dir.join(SHELL_ICONS_MARKER);
    let saved = std::fs::read_to_string(&marker).ok();
    if !needs_shell_refresh(saved.as_deref(), &version) {
        return None;
    }
    Some(std::thread::spawn(move || {
        notify();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(&marker, version);
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_refresh_is_recorded_once_for_each_installed_version() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("settings");
        let (tx, rx) = std::sync::mpsc::channel();
        for (version, needed) in [("1", true), ("1", false), ("2", true)] {
            let tx = tx.clone();
            let worker = refresh_icons(dir.clone(), version.into(), move || tx.send(()).unwrap());
            assert_eq!(worker.is_some(), needed);
            if let Some(worker) = worker {
                worker.join().unwrap();
            }
            assert_eq!(rx.try_recv().is_ok(), needed);
            assert_eq!(
                std::fs::read_to_string(dir.join(SHELL_ICONS_MARKER)).unwrap(),
                version
            );
        }
    }

    #[test]
    fn refreshes_once_per_version() {
        assert!(needs_shell_refresh(None, "0.1.27"));
        assert!(needs_shell_refresh(Some("0.1.26"), "0.1.27"));
        assert!(!needs_shell_refresh(Some("0.1.27"), "0.1.27"));
        assert!(!needs_shell_refresh(Some("0.1.27\n"), "0.1.27"));
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::Shell::{
        GetCurrentProcessExplicitAppUserModelID, SHChangeNotify,
        SetCurrentProcessExplicitAppUserModelID, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, LoadImageW, SendMessageW, HICON, ICON_BIG, ICON_SMALL, IMAGE_ICON,
        LR_DEFAULTCOLOR, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
    };

    /// The icons [`set_window_icons`] gave the window (as addresses: an `HICON` is not `Send`).
    /// They are not shared (`LR_SHARED` would hand back one size for both), so they are
    /// destroyed when replaced or when the window is gone.
    static WINDOW_ICONS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    fn destroy(icons: Vec<usize>) {
        for icon in icons {
            // SAFETY: each address is an icon this module loaded and no window uses any more.
            unsafe { DestroyIcon(icon as HICON) };
        }
    }

    pub fn release_window_icons() {
        let icons = std::mem::take(&mut *WINDOW_ICONS.lock().unwrap_or_else(|e| e.into_inner()));
        destroy(icons);
    }

    pub fn notify_icons_changed() {
        // SAFETY: no item pointers are passed with SHCNE_ASSOCCHANGED.
        unsafe {
            SHChangeNotify(
                SHCNE_ASSOCCHANGED as i32,
                SHCNF_IDLIST,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
    }

    /// The resource ID tauri-build gives the app icon (`icons/icon.ico`) in the app exe.
    const APP_ICON_ID: u16 = tauri::utils::platform::WINDOWS_APP_ICON_RESOURCE_ID;

    pub fn set_app_user_model_id(id: &str) -> Result<(), i32> {
        let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call.
        let hr = unsafe { SetCurrentProcessExplicitAppUserModelID(wide.as_ptr()) };
        if hr < 0 {
            Err(hr)
        } else {
            Ok(())
        }
    }

    /// The process's explicit AppUserModelID, if it has one.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn app_user_model_id() -> Option<String> {
        let mut out: *mut u16 = std::ptr::null_mut();
        // SAFETY: on success `out` is a NUL-terminated string the caller frees with
        // CoTaskMemFree; it is read up to the NUL and then freed.
        unsafe {
            if GetCurrentProcessExplicitAppUserModelID(&mut out) < 0 || out.is_null() {
                return None;
            }
            let len = (0..).take_while(|&i| *out.add(i) != 0).count();
            let id = String::from_utf16_lossy(std::slice::from_raw_parts(out, len));
            windows_sys::Win32::System::Com::CoTaskMemFree(out as *const c_void);
            Some(id)
        }
    }

    pub fn set_window_icons(hwnd: *mut c_void) {
        let mut loaded = Vec::new();
        // SAFETY: `hwnd` is the live window Tauri created in this process; the icons are loaded
        // from this exe's own resources and kept alive (WINDOW_ICONS) while the window uses them.
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            let dpi = match GetDpiForWindow(hwnd) {
                0 => 96,
                dpi => dpi,
            };
            for (cx, cy) in [(SM_CXICON, SM_CYICON), (SM_CXSMICON, SM_CYSMICON)] {
                let icon = LoadImageW(
                    module,
                    APP_ICON_ID as usize as *const u16,
                    IMAGE_ICON,
                    GetSystemMetricsForDpi(cx, dpi),
                    GetSystemMetricsForDpi(cy, dpi),
                    LR_DEFAULTCOLOR,
                );
                if icon.is_null() {
                    eprintln!("could not load the app icon resource");
                    destroy(loaded);
                    return;
                }
                loaded.push(icon as usize);
            }
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, loaded[0] as isize);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, loaded[1] as isize);
        }
        let previous = std::mem::replace(
            &mut *WINDOW_ICONS.lock().unwrap_or_else(|e| e.into_inner()),
            loaded,
        );
        destroy(previous);
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn sets_the_process_app_id() {
            super::set_app_user_model_id("dev.tamma.desktop.test").unwrap();
            assert_eq!(
                super::app_user_model_id().as_deref(),
                Some("dev.tamma.desktop.test")
            );
        }
    }
}
