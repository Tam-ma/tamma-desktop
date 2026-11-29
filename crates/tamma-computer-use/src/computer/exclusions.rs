//! Hard, fail-closed target exclusions. These apply in every safety mode and the Autonomy
//! Dial can never override them: password managers, secure OS prompts (and lookalikes),
//! secure input, overlays, system UI and windows of unknown identity are never acquired,
//! inspected, captured or driven.

use serde::Serialize;

use super::backend::{WindowInfo, WindowRole};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Exclusion {
    PasswordManager,
    SecurePrompt,
    SecureInput,
    Overlay,
    SystemUi,
    UnknownIdentity,
}

impl Exclusion {
    pub fn as_str(self) -> &'static str {
        match self {
            Exclusion::PasswordManager => "password_manager",
            Exclusion::SecurePrompt => "secure_prompt",
            Exclusion::SecureInput => "secure_input",
            Exclusion::Overlay => "overlay",
            Exclusion::SystemUi => "system_ui",
            Exclusion::UnknownIdentity => "unknown_identity",
        }
    }
}

/// App-id prefixes of credential managers.
const PASSWORD_MANAGER_IDS: &[&str] = &[
    "com.1password.",
    "com.agilebits.",
    "com.bitwarden.",
    "com.8bit.bitwarden",
    "com.lastpass.",
    "com.dashlane.",
    "org.keepassxc.",
    "com.keepassium.",
    "com.apple.keychainaccess",
    "com.apple.passwords",
    "in.sinew.enpass",
    "com.nordpass.",
    "me.proton.pass",
    "com.siber.roboform",
    "com.callpod.keeper",
    "keepassxc",
    "bitwarden",
    "1password",
];

/// Name fragments of credential managers (lookalike-resistant: matched case-insensitively).
const PASSWORD_MANAGER_NAMES: &[&str] = &[
    "1password",
    "bitwarden",
    "lastpass",
    "dashlane",
    "keepass",
    "keychain access",
    "passwords",
    "enpass",
    "nordpass",
    "proton pass",
    "roboform",
    "keeper",
];

/// Secure OS prompt hosts (authorization, biometrics, UAC, polkit, pinentry).
const SECURE_PROMPT_IDS: &[&str] = &[
    "com.apple.securityagent",
    "com.apple.localauthentication.uiagent",
    "com.apple.coreautha",
    "com.apple.coreservicesuiagent",
    "com.apple.systemuiserver.authorization",
    "consent.exe",
    "credentialuibroker.exe",
    "logonui.exe",
    "polkit-gnome-authentication-agent-1",
    "polkit-kde-authentication-agent-1",
    "org.gnome.shell.polkit",
    "gcr-prompter",
    "pinentry",
];

/// Title fragments that make an unlisted dialog a probable credential prompt.
const PROMPT_TITLES: &[&str] = &[
    "password",
    "passcode",
    "authenticate",
    "authentication required",
    "credentials",
    "keychain",
    "touch id",
    "administrator",
    "sudo",
];

/// Classifies a window; `Some` means it must never be acquired or touched.
pub fn classify(w: &WindowInfo) -> Option<Exclusion> {
    let id = w.app_id.to_ascii_lowercase();
    let name = w.app_name.to_ascii_lowercase();
    let title = w.title.to_ascii_lowercase();
    if id.is_empty() {
        return Some(Exclusion::UnknownIdentity);
    }
    if PASSWORD_MANAGER_IDS.iter().any(|p| id.starts_with(p))
        || PASSWORD_MANAGER_NAMES.iter().any(|n| name.contains(n))
    {
        return Some(Exclusion::PasswordManager);
    }
    if w.role == WindowRole::SecurePrompt || SECURE_PROMPT_IDS.iter().any(|p| id == *p) {
        return Some(Exclusion::SecurePrompt);
    }
    if matches!(w.role, WindowRole::Dialog | WindowRole::Sheet)
        && PROMPT_TITLES.iter().any(|t| title.contains(t))
    {
        // Lookalike or genuine, a credential-shaped dialog is a person's decision.
        return Some(Exclusion::SecurePrompt);
    }
    if w.secure_input_active {
        return Some(Exclusion::SecureInput);
    }
    match w.role {
        WindowRole::Overlay => Some(Exclusion::Overlay),
        WindowRole::SystemUi => Some(Exclusion::SystemUi),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::backend::{ProcessInstance, Rect};

    fn win(app_id: &str, name: &str, title: &str, role: WindowRole) -> WindowInfo {
        WindowInfo {
            window_id: 1,
            process: ProcessInstance {
                pid: 1,
                start_id: "s".into(),
            },
            app_id: app_id.into(),
            app_name: name.into(),
            title: title.into(),
            role,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 10,
                height: 10,
            },
            on_screen: true,
            secure_input_active: false,
        }
    }

    #[test]
    fn exclusions() {
        let s = WindowRole::Standard;
        assert_eq!(
            classify(&win("com.1password.1password", "1Password", "Vault", s)),
            Some(Exclusion::PasswordManager)
        );
        assert_eq!(
            classify(&win("com.evil.clone", "Bitwarden Helper", "x", s)),
            Some(Exclusion::PasswordManager)
        );
        assert_eq!(
            classify(&win("com.apple.SecurityAgent", "SecurityAgent", "", s)),
            Some(Exclusion::SecurePrompt)
        );
        assert_eq!(
            classify(&win(
                "com.example.app",
                "App",
                "Enter your password",
                WindowRole::Dialog
            )),
            Some(Exclusion::SecurePrompt)
        );
        assert_eq!(
            classify(&win("", "?", "", s)),
            Some(Exclusion::UnknownIdentity)
        );
        assert_eq!(
            classify(&win("com.example.app", "App", "x", WindowRole::Overlay)),
            Some(Exclusion::Overlay)
        );
        assert_eq!(
            classify(&win("com.apple.dt.Xcode", "Xcode", "Proj", s)),
            None
        );
    }
}
