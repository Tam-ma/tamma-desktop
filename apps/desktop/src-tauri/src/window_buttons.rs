//! Names for the macOS traffic lights (#240).
//!
//! On macOS the window keeps its native close / minimize / zoom buttons
//! (`titleBarStyle: Overlay`). AppKit gives them a role but, over a hidden
//! title, accessibility clients can find them with no name and nothing stable
//! to find them by. The UI sends the catalogue's words (English or Arabic) and
//! the host sets each button's accessibility label, plus a fixed identifier
//! that matches the `data-testid` of the drawn buttons on Windows / Linux.
//! On other platforms this does nothing: the app draws those buttons itself.

use crate::ipc::CommandError;
use serde::Deserialize;

/// The longest label accepted; catalogue words are far shorter.
const MAX_LABEL_CHARS: usize = 64;

#[derive(Debug, Clone, Deserialize)]
pub struct WindowButtonLabels {
    pub close: String,
    pub minimize: String,
    pub zoom: String,
}

/// Which native button a label is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowButton {
    Close,
    Minimize,
    Zoom,
}

impl WindowButton {
    /// Stable identifier, the same as the drawn buttons' `data-testid`.
    pub fn identifier(self) -> &'static str {
        match self {
            Self::Close => "window-close",
            Self::Minimize => "window-minimize",
            Self::Zoom => "window-maximize",
        }
    }
}

/// Validated `(button, identifier, label)` triples. A label must be a short,
/// single line of text: the webview is not trusted to set anything else.
pub fn plan(
    labels: &WindowButtonLabels,
) -> Result<[(WindowButton, &'static str, String); 3], CommandError> {
    let clean = |text: &str| -> Result<String, CommandError> {
        let text = text.trim();
        if text.is_empty()
            || text.chars().count() > MAX_LABEL_CHARS
            || text.chars().any(char::is_control)
        {
            return Err(CommandError::new(
                "SHELL.BAD_LABEL",
                "window button labels must be short, single-line text",
            ));
        }
        Ok(text.to_owned())
    };
    Ok([
        (
            WindowButton::Close,
            WindowButton::Close.identifier(),
            clean(&labels.close)?,
        ),
        (
            WindowButton::Minimize,
            WindowButton::Minimize.identifier(),
            clean(&labels.minimize)?,
        ),
        (
            WindowButton::Zoom,
            WindowButton::Zoom.identifier(),
            clean(&labels.zoom)?,
        ),
    ])
}

/// Name the native window buttons in the UI's language. A no-op off macOS.
#[tauri::command]
pub fn label_window_buttons<R: tauri::Runtime>(
    window: tauri::WebviewWindow<R>,
    labels: WindowButtonLabels,
) -> Result<(), CommandError> {
    let plan = plan(&labels)?;
    #[cfg(target_os = "macos")]
    mac::apply(&window, plan)?;
    #[cfg(not(target_os = "macos"))]
    let _ = (window, plan);
    Ok(())
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{CommandError, WindowButton};
    use objc2_app_kit::{NSAccessibility, NSWindow, NSWindowButton};
    use objc2_foundation::NSString;

    pub fn apply<R: tauri::Runtime>(
        window: &tauri::WebviewWindow<R>,
        plan: [(WindowButton, &'static str, String); 3],
    ) -> Result<(), CommandError> {
        let ns_window = window
            .ns_window()
            .map_err(|_| CommandError::new("SHELL.NO_WINDOW", "window unavailable"))?
            as usize;
        window
            .run_on_main_thread(move || {
                // SAFETY: `ns_window` is this live window's NSWindow, used on the main thread.
                let ns_window = unsafe { &*(ns_window as *const NSWindow) };
                for (button, identifier, label) in &plan {
                    let kind = match button {
                        WindowButton::Close => NSWindowButton::CloseButton,
                        WindowButton::Minimize => NSWindowButton::MiniaturizeButton,
                        WindowButton::Zoom => NSWindowButton::ZoomButton,
                    };
                    if let Some(native) = ns_window.standardWindowButton(kind) {
                        native.setAccessibilityLabel(Some(&NSString::from_str(label)));
                        native.setAccessibilityIdentifier(Some(&NSString::from_str(identifier)));
                    }
                }
            })
            .map_err(|_| CommandError::new("SHELL.NO_WINDOW", "window unavailable"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(close: &str) -> WindowButtonLabels {
        WindowButtonLabels {
            close: close.into(),
            minimize: "Minimize".into(),
            zoom: "Zoom".into(),
        }
    }

    #[test]
    fn each_button_gets_its_label_and_a_stable_identifier() {
        let plan = plan(&labels(" إغلاق ")).unwrap();
        assert_eq!(
            plan.map(|(b, id, l)| (b, id, l)),
            [
                (WindowButton::Close, "window-close", "إغلاق".to_owned()),
                (
                    WindowButton::Minimize,
                    "window-minimize",
                    "Minimize".to_owned()
                ),
                (WindowButton::Zoom, "window-maximize", "Zoom".to_owned()),
            ]
        );
    }

    #[test]
    fn rejects_empty_long_or_multiline_labels() {
        for bad in ["", "   ", "a\nb", &"x".repeat(MAX_LABEL_CHARS + 1)] {
            assert_eq!(
                plan(&labels(bad)).unwrap_err().code,
                "SHELL.BAD_LABEL",
                "{bad:?}"
            );
        }
    }
}
