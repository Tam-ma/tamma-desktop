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

    fn folder(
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
                        "CLAUDE_CONFIG_DIR" => ".claude",
                        "CODEX_HOME" => ".codex",
                        "CURSOR_CONFIG_DIR" => ".cursor",
                        "PI_CODING_AGENT_DIR" => ".pi/agent",
                        "GEMINI_HOME" => ".gemini",
                        _ => return None,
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

    pub fn check_host_folder(
        &self,
        mode: &AccountHome,
        driver: &DriverKind,
    ) -> Result<(), HubError> {
        if *mode == AccountHome::System || *driver == DriverKind::Codex {
            if let Some(var) = driver.profile_env_var() {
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
        if *driver == DriverKind::Codex && *mode != AccountHome::System {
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
            if let Ok(relative) = path.strip_prefix("~") {
                *path = self
                    .home()
                    .ok_or_else(|| HubError::invalid("Home directory is unavailable"))?
                    .join(relative);
            }
            check_custom_path(path)?;
            *path = resolved(path)?;
            if path.starts_with(resolved(self.layout.root())?) {
                return Err(HubError::invalid(
                    "Choose a folder outside Tamma's managed profiles",
                ));
            }
        }
        let folder = self
            .folder(mode, driver, id)
            .map(|p| resolved(&p))
            .transpose()?;
        for other in registry.list(false) {
            if other.instance_id.fold_key() == id.fold_key() {
                continue;
            }
            let same_system = *mode == AccountHome::System
                && other.account_home == AccountHome::System
                && other.driver == *driver
                && driver.default_billing() == crate::ids::Billing::Subscription;
            let other_folder = self.folder(&other.account_home, &other.driver, &other.instance_id);
            if same_system
                || folder.is_some() && other_folder.map(|p| resolved(&p)).transpose()? == folder
            {
                return Err(HubError::conflict(format!(
                    "Account folder already used by {}",
                    other.instance_id
                )));
            }
        }
        if let AccountHome::Custom(path) = mode {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&*path)?;
            check_custom_path(path)?;
        }
        Ok(())
    }
}

// Check again at launch because an external folder can be replaced after registration.
pub(crate) fn check_custom_path(path: &Path) -> Result<(), HubError> {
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
