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

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::Shell::{
        GetCurrentProcessExplicitAppUserModelID, SetCurrentProcessExplicitAppUserModelID,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXICON,
        SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
    };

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
        // SAFETY: `hwnd` is the live window Tauri created on this thread's process; the icon is
        // loaded from this exe's own resources. The icons are not destroyed: the window keeps
        // using them for as long as the app runs (it hides rather than closes).
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            let dpi = match GetDpiForWindow(hwnd) {
                0 => 96,
                dpi => dpi,
            };
            for (kind, cx, cy) in [
                (ICON_BIG, SM_CXICON, SM_CYICON),
                (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
            ] {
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
                    return;
                }
                SendMessageW(hwnd, WM_SETICON, kind as usize, icon as isize);
            }
        }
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
