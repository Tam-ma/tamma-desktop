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
            if let Some(raw) = path.to_str() {
                *path = PathBuf::from(raw.trim());
            }
            if let Ok(relative) = path.strip_prefix("~") {
                *path = self
                    .home()
                    .ok_or_else(|| HubError::invalid("Home directory is unavailable"))?
                    .join(relative);
            }
            check_custom_path(path)?;
            *path = resolved(path)?;
            let providers = resolved(self.layout.root())?;
            let state = if providers
                .file_name()
                .is_some_and(|name| name == "providers")
            {
                providers.parent().unwrap_or(&providers)
            } else {
                &providers
            };
            if identity(path).starts_with(identity(state)) {
                return Err(HubError::invalid(
                    "Choose an account folder outside Tamma's state directory",
                ));
            }
            if path.ancestors().any(|dir| {
                dir.join(".git").exists()
                    || (dir.join("HEAD").is_file()
                        && dir.join("objects").is_dir()
                        && dir.join("refs").is_dir())
            }) {
                return Err(HubError::invalid(
                    "Choose an account folder outside a Git repository",
                ));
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

// Use the same comparison for existing directories and missing path components.
fn identity(path: &Path) -> PathBuf {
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
}
