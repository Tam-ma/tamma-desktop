//! Resolve account directories against the same environment used for CLI launches.
use crate::error::HubError;
use crate::ids::{DriverKind, ProviderInstanceId};
use crate::profiles::ProfileLayout;
use crate::registry::{AccountHome, Registry};
use std::path::{Component, Path, PathBuf};

pub(crate) struct AccountFolders<'a> {
    pub layout: &'a ProfileLayout,
    pub ambient: &'a [(String, String)],
}

impl AccountFolders<'_> {
    fn env(&self, key: &str) -> Option<PathBuf> {
        self.ambient
            .iter()
            .rev()
            .find(|(k, v)| k.eq_ignore_ascii_case(key) && !v.is_empty())
            .map(|(_, v)| PathBuf::from(v))
    }

    fn home(&self) -> Option<PathBuf> {
        self.env(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
    }

    pub(crate) fn folder(
        &self,
        mode: &AccountHome,
        driver: &DriverKind,
        id: &ProviderInstanceId,
    ) -> Option<PathBuf> {
        match mode {
            AccountHome::Custom(path) => Some(path.clone()),
            AccountHome::Isolated => {
                let profile = self.layout.profile(id, driver);
                if *driver == DriverKind::OpenCode {
                    Some(profile.data.join("opencode"))
                } else {
                    Some(profile.driver_home.unwrap_or(profile.home))
                }
            }
            AccountHome::System if *driver == DriverKind::OpenCode => self
                .env("XDG_DATA_HOME")
                .or_else(|| Some(self.home()?.join(".local/share")))
                .map(|base| base.join("opencode")),
            AccountHome::System => {
                let var = driver.profile_env_var()?;
                self.env(var).or_else(|| {
                    Some(self.home()?.join(match var {
                        "XDG_CONFIG_HOME" => ".config",
                        _ => tamma_core::tool_folders::default_folder(var)?,
                    }))
                })
            }
        }
    }

    pub fn display(
        &self,
        mode: &AccountHome,
        driver: &DriverKind,
        id: &ProviderInstanceId,
    ) -> Option<PathBuf> {
        let path = self.folder(mode, driver, id)?;
        if let Some(home) = self.home() {
            if let Ok(rel) = path.strip_prefix(&home) {
                return Some(Path::new("~").join(rel));
            }
        }
        Some(path)
    }

    /// The session variable that redirects this tool's normal folder, when one does. Tool
    /// account-folder variables are never inherited, so only XDG folders can remain.
    pub fn normal_source(&self, driver: &DriverKind) -> Option<&'static str> {
        let var = if *driver == DriverKind::OpenCode {
            "XDG_DATA_HOME"
        } else {
            driver.profile_env_var()?
        };
        self.env(var).map(|_| var)
    }

    pub fn check_host_folder(
        &self,
        mode: &AccountHome,
        driver: &DriverKind,
    ) -> Result<(), HubError> {
        if *mode == AccountHome::Isolated
            && matches!(driver, DriverKind::AcpRegistry(_))
            && driver.profile_env_var().is_none()
        {
            return Err(HubError::invalid(
                "This agent has no supported separate account folder",
            ));
        }
        if *mode == AccountHome::System
            || (driver.profile_env_var() == Some("CODEX_HOME") && *mode == AccountHome::Isolated)
        {
            let var = if *driver == DriverKind::OpenCode {
                Some("XDG_DATA_HOME")
            } else {
                driver.profile_env_var()
            };
            if let Some(var) = var {
                if self.env(var).is_some_and(|path| !path.is_absolute()) {
                    return Err(HubError::invalid(format!(
                        "{var} must contain an absolute folder path"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn prepare_codex(
        &self,
        mode: &AccountHome,
        driver: &DriverKind,
        id: &ProviderInstanceId,
    ) -> Result<(), HubError> {
        if driver.profile_env_var() == Some("CODEX_HOME") && *mode == AccountHome::Isolated {
            let shared = self
                .folder(&AccountHome::System, driver, id)
                .filter(|p| p.is_absolute())
                .ok_or_else(|| HubError::invalid("Normal Codex home is unavailable"))?;
            let account = self
                .folder(mode, driver, id)
                .ok_or_else(|| HubError::invalid("Codex account folder is unavailable"))?;
            crate::codex_overlay::prepare(&shared, &account)?;
        }
        Ok(())
    }

    /// The folder as the person chose it: trimmed, `~` expanded, trailing separators removed.
    /// Nothing else changes: no symbolic links resolved, no case changed.
    pub(crate) fn as_chosen(&self, path: &Path) -> Result<PathBuf, HubError> {
        let Some(raw) = path.to_str() else {
            return Ok(path.to_owned());
        };
        let raw = raw.trim();
        let mut chosen = match raw.strip_prefix('~') {
            Some(rest) if rest.chars().next().is_none_or(std::path::is_separator) => {
                let home = self
                    .home()
                    .ok_or_else(|| HubError::invalid("Home directory is unavailable"))?;
                let rest = rest.trim_start_matches(std::path::is_separator);
                if rest.is_empty() {
                    home
                } else {
                    home.join(rest)
                }
            }
            _ => PathBuf::from(raw),
        };
        while chosen
            .to_str()
            .is_some_and(|s| s.ends_with(std::path::is_separator))
            && chosen.parent().is_some()
        {
            let mut s = chosen.into_os_string().into_string().unwrap_or_default();
            s.pop();
            chosen = PathBuf::from(s);
        }
        Ok(chosen)
    }

    fn check_outside_state_and_git(&self, canonical: &Path) -> Result<(), HubError> {
        let providers = resolved(self.layout.root())?;
        let state = if providers
            .file_name()
            .is_some_and(|name| name == "providers")
        {
            providers.parent().unwrap_or(&providers)
        } else {
            &providers
        };
        if identity(canonical).starts_with(identity(state)) {
            return Err(HubError::invalid(
                "Choose an account folder outside Tamma's state directory",
            ));
        }
        if canonical.ancestors().any(|dir| {
            dir.join(".git").exists()
                || (dir.join("HEAD").is_file()
                    && dir.join("objects").is_dir()
                    && dir.join("refs").is_dir())
        }) {
            return Err(HubError::invalid(
                "Choose an account folder outside a Git repository",
            ));
        }
        Ok(())
    }

    pub fn validate(
        &self,
        mode: &mut AccountHome,
        driver: &DriverKind,
        id: &ProviderInstanceId,
        registry: &Registry,
    ) -> Result<(), HubError> {
        self.check_host_folder(mode, driver)?;
        if let AccountHome::Custom(path) = mode {
            if driver.profile_env_var().is_none() {
                return Err(HubError::invalid(
                    "This tool does not support a custom account folder",
                ));
            }
            // Kept exactly as chosen: a tool can key its saved sign-in on the folder's spelling
            // (Claude names its Keychain item after the exact `CLAUDE_CONFIG_DIR` text), so a
            // resolved or re-cased path would look like a new, signed-out folder.
            *path = self.as_chosen(path)?;
            check_custom_path(path)?;
            // The resolved form is only for the checks below, never stored or launched.
            let canonical = resolved(path)?;
            if *driver != DriverKind::OpenCode
                && self
                    .folder(&AccountHome::System, driver, id)
                    .filter(|normal| normal.is_absolute())
                    .map(|normal| resolved(&normal))
                    .transpose()?
                    .is_some_and(|normal| identity(&normal) == identity(&canonical))
            {
                // The tool's own default folder is its normal sign-in: launching with the
                // variable unset is what the tool itself does, and what it saved the login under.
                *mode = AccountHome::System;
                self.check_host_folder(mode, driver)?;
            } else {
                self.check_outside_state_and_git(&canonical)?;
            }
        }
        let folder = self
            .folder(mode, driver, id)
            .map(|p| resolved(&p).map(|canonical| identity(&canonical)))
            .transpose()?;
        for other in registry.list(false) {
            if other.instance_id.fold_key() == id.fold_key() {
                continue;
            }
            let same_system = *mode == AccountHome::System
                && other.account_home == AccountHome::System
                && other.driver.system_tool() == driver.system_tool()
                && driver.default_billing() == crate::ids::Billing::Subscription;
            let other_folder = self
                .folder(&other.account_home, &other.driver, &other.instance_id)
                .filter(|p| p.is_absolute());
            if same_system
                || folder.is_some()
                    && other_folder
                        .map(|p| resolved(&p).map(|canonical| identity(&canonical)))
                        .transpose()?
                        == folder
            {
                return Err(HubError::conflict(format!(
                    "Account folder already used by {}",
                    other.instance_id
                )));
            }
        }
        Ok(())
    }
}

// Use the same comparison for existing directories and missing path components. For
// comparisons only: never store or launch this form.
pub(crate) fn identity(path: &Path) -> PathBuf {
    if cfg!(any(windows, target_os = "macos")) {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_owned()
    }
}

pub(crate) fn create_custom(mode: &AccountHome) -> Result<(), HubError> {
    if let AccountHome::Custom(path) = mode {
        check_custom_path(path)?;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(path)?;
        check_custom_path(path)?;
    }
    Ok(())
}

// Check again at launch because an external folder can be replaced after registration.
pub(crate) fn check_custom_path(path: &Path) -> Result<(), HubError> {
    // Reject namespace syntax before any filesystem call, including alternate separators.
    if path
        .as_os_str()
        .as_encoded_bytes()
        .get(..2)
        .is_some_and(|p| p.iter().all(|c| matches!(c, b'/' | b'\\')))
    {
        return Err(HubError::invalid(
            "Choose a local folder outside Windows device or network namespaces",
        ));
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_)))
    {
        return Err(HubError::invalid("Choose a local drive folder"));
    }
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(HubError::invalid(
            "Choose an absolute folder path without '..'",
        ));
    }
    for ancestor in path.ancestors() {
        if ancestor.is_symlink() {
            return Err(HubError::invalid(
                "Account folder must not traverse a symbolic link",
            ));
        }
    }
    Ok(())
}

// Resolve existing ancestors even when a CLI hasn't created its default folder yet.
pub(crate) fn resolved(path: &Path) -> Result<PathBuf, HubError> {
    match tamma_core::paths::canonicalize(path) {
        Ok(p) => Ok(p),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .ok_or_else(|| HubError::invalid("Invalid folder"))?;
            let name = path
                .file_name()
                .ok_or_else(|| HubError::invalid("Invalid folder"))?;
            Ok(resolved(parent)?.join(name))
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod review_regressions {
    use super::*;
    #[cfg(any(target_os = "macos", windows))]
    use crate::registry::InstanceSpec;

    #[test]
    fn custom_codex_preserves_its_existing_home() {
        let temp = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(temp.path()).unwrap();
        let custom = home.join("work");
        std::fs::create_dir_all(custom.join("sessions")).unwrap();
        std::fs::write(custom.join("sessions/existing"), b"fixture").unwrap();
        let layout = ProfileLayout::new(home.join("state/providers")).unwrap();
        let ambient = vec![(
            "CODEX_HOME".into(),
            home.join("normal").display().to_string(),
        )];
        let folders = AccountFolders {
            layout: &layout,
            ambient: &ambient,
        };
        folders
            .prepare_codex(
                &AccountHome::Custom(custom.clone()),
                &DriverKind::Codex,
                &ProviderInstanceId::parse("work").unwrap(),
            )
            .unwrap();
        assert!(!custom.join("plugins").exists());
        assert!(!home.join("normal").exists());
        assert_eq!(
            std::fs::read(custom.join("sessions/existing")).unwrap(),
            b"fixture"
        );
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn reserves_uncreated_default_folder_across_case_variants() {
        let temp = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(temp.path()).unwrap();
        let ambient = vec![(
            "CLAUDE_CONFIG_DIR".into(),
            home.join(".claude").display().to_string(),
        )];
        let layout = ProfileLayout::new(home.join("state/providers")).unwrap();
        let folders = AccountFolders {
            layout: &layout,
            ambient: &ambient,
        };
        let mut accounts = Registry::default();
        accounts
            .create(
                InstanceSpec {
                    instance_id: "normal".into(),
                    driver: "claude".into(),
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let conflict = folders.validate(
            &mut AccountHome::Custom(home.join(".CLAUDE")),
            &DriverKind::ClaudeAgent,
            &ProviderInstanceId::parse("work").unwrap(),
            &accounts,
        );
        assert!(
            conflict.is_err(),
            "Case variant claimed the reserved folder"
        );
        assert!(!home.join(".CLAUDE").exists());
    }

    #[test]
    fn rejects_windows_network_device_and_verbatim_namespaces() {
        for input in [
            "//localhost/share/config",
            "//./C:/config",
            "//?/C:/folder/../config",
            r"\\localhost\share\config",
            r"\\.\C:\config",
            r"\\?\C:\folder\..\config",
        ] {
            assert!(
                check_custom_path(Path::new(input)).is_err(),
                "accepted {input}"
            );
        }
    }

    fn claude_accounts(home: &Path) -> (ProfileLayout, Vec<(String, String)>) {
        let layout = ProfileLayout::new(home.join("state/providers")).unwrap();
        // `HOME` on Unix, `USERPROFILE` on Windows.
        (
            layout,
            vec![
                ("HOME".into(), home.display().to_string()),
                ("USERPROFILE".into(), home.display().to_string()),
            ],
        )
    }

    #[test]
    fn custom_folder_is_stored_as_chosen() {
        let temp = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(temp.path()).unwrap();
        std::fs::create_dir_all(home.join(".claude-msd")).unwrap();
        let (layout, ambient) = claude_accounts(&home);
        let folders = AccountFolders {
            layout: &layout,
            ambient: &ambient,
        };
        let id = ProviderInstanceId::parse("msd").unwrap();
        let exact = home.join(".claude-msd");
        for typed in [
            "~/.claude-msd".to_owned(),
            "  ~/.claude-msd/ ".to_owned(),
            format!("{}//", exact.display()),
        ] {
            let mut mode = AccountHome::Custom(PathBuf::from(typed.clone()));
            folders
                .validate(
                    &mut mode,
                    &DriverKind::ClaudeAgent,
                    &id,
                    &Registry::default(),
                )
                .unwrap();
            assert_eq!(mode, AccountHome::Custom(exact.clone()), "{typed}");
        }
        // A different spelling of the same folder is kept as typed, not re-cased.
        #[cfg(any(target_os = "macos", windows))]
        {
            let mut mode = AccountHome::Custom(home.join(".CLAUDE-MSD"));
            folders
                .validate(
                    &mut mode,
                    &DriverKind::ClaudeAgent,
                    &id,
                    &Registry::default(),
                )
                .unwrap();
            assert_eq!(mode, AccountHome::Custom(home.join(".CLAUDE-MSD")));
        }
    }

    #[test]
    fn the_default_folder_chosen_by_path_is_the_normal_sign_in() {
        let temp = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(temp.path()).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let (layout, ambient) = claude_accounts(&home);
        let folders = AccountFolders {
            layout: &layout,
            ambient: &ambient,
        };
        let id = ProviderInstanceId::parse("main").unwrap();
        for typed in ["~/.claude", "~/.claude/"] {
            let mut mode = AccountHome::Custom(typed.into());
            folders
                .validate(
                    &mut mode,
                    &DriverKind::ClaudeAgent,
                    &id,
                    &Registry::default(),
                )
                .unwrap();
            assert_eq!(mode, AccountHome::System, "{typed}");
        }
        // Codex too: its default folder is ~/.codex.
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        let mut mode = AccountHome::Custom(home.join(".codex"));
        folders
            .validate(&mut mode, &DriverKind::Codex, &id, &Registry::default())
            .unwrap();
        assert_eq!(mode, AccountHome::System);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_through_a_symbolic_link_is_refused_never_resolved() {
        let temp = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(temp.path()).unwrap();
        std::fs::create_dir_all(home.join("real/.claude-x")).unwrap();
        std::os::unix::fs::symlink(home.join("real"), home.join("link")).unwrap();
        let (layout, ambient) = claude_accounts(&home);
        let folders = AccountFolders {
            layout: &layout,
            ambient: &ambient,
        };
        let mut mode = AccountHome::Custom(home.join("link/.claude-x"));
        let err = folders
            .validate(
                &mut mode,
                &DriverKind::ClaudeAgent,
                &ProviderInstanceId::parse("x").unwrap(),
                &Registry::default(),
            )
            .unwrap_err();
        assert!(err.message.contains("symbolic link"), "{}", err.message);
        // Not swapped for the link's target either.
        assert_eq!(mode, AccountHome::Custom(home.join("link/.claude-x")));
    }
}
