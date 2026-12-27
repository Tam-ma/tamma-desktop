//! Restricted provider launch environments (D3-1 AC3).
//!
//! A provider process starts from an **empty** environment. Only a documented allowlist of base
//! OS values is copied from the daemon's ambient environment. System accounts keep their CLI
//! directories. Separate accounts point those directories at the private profile. API keys
//! arrive through an explicit binding. Inherited
//! provider/cloud tokens, agent sockets and loader/runtime injection variables never reach the
//! child — matching is ASCII case-insensitive so mixed-case Windows names cannot slip through.

use std::collections::BTreeMap;

use crate::error::HubError;
use crate::profiles::InstanceProfile;
use crate::registry::ProviderInstance;

/// Base OS values a provider may inherit.
pub const BASE_ALLOWLIST: &[&str] = &[
    "PATH",
    "NPM_CONFIG_PREFIX",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TERM",
    "COLORTERM",
    "TZ",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
];

/// Variables the launcher owns; overrides may not set them.
const ISOLATION_VARS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
    "TMPDIR",
    "TEMP",
    "TMP",
    "GOOSE_PATH_ROOT",
    "KIMI_CODE_HOME",
    "KIMI_SHARE_DIR",
    "QWEN_HOME",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "GEMINI_HOME",
    "CURSOR_CONFIG_DIR",
    "PI_CODING_AGENT_DIR",
    "PATH",
    "TAMMA_AGENT_SESSION",
];

/// Exact names that inject code, leak sockets or carry ambient credentials.
const FORBIDDEN_EXACT: &[&str] = &[
    "TAMMA_USER_SESSION_SECRET",
    "TAMMA_USER_SESSION",
    "TAMMA_CONSENT_EXECUTABLE",
    // Secrets `tamma unattended` / `tamma ai login` read (`tamma_core::unattended::SECRET_ENV`).
    "TAMMA_JEV_KEY",
    "TAMMA_SEAT_JWT",
    // Where agy keeps its sign-in, and whether it updates itself: Tamma sets these.
    "AGY_ACP_FORCE_FILE_STORAGE",
    "AGY_CLI_FORCE_FILE_TOKEN_STORAGE",
    "AGY_CLI_DISABLE_AUTO_UPDATE",
    "GEMINI_HOME",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONHOME",
    "RUBYOPT",
    "RUBYLIB",
    "PERL5OPT",
    "PERL5LIB",
    // Bare cd operands in approved command lists resolve against the checked cwd.
    "CDPATH",
    "BASH_ENV",
    "ENV",
    "PROMPT_COMMAND",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GPG_AGENT_INFO",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "KUBECONFIG",
    "DOCKER_CONFIG",
    "NPM_CONFIG_USERCONFIG",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    // Set by the launcher for isolation.
    "GOOSE_DISABLE_KEYRING",
    // Windows system locations and how commands are found and run.
    "COMSPEC",
    "PATHEXT",
    "SYSTEMROOT",
    "WINDIR",
    "SYSTEMDRIVE",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMDATA",
    // Where npm installs and finds programs.
    "NPM_CONFIG_PREFIX",
    // Shell start-up files and word splitting.
    "ZDOTDIR",
    "IFS",
    // Programs Git runs.
    "GIT_SSH_COMMAND",
    "GIT_SSH",
    "GIT_EXEC_PATH",
    "GIT_EXTERNAL_DIFF",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_NO_LAZY_FETCH",
    // Set by the launcher: no pager for an agent's commands.
    "GIT_PAGER",
    "PAGER",
    // Curl/wget startup config and proxy variables cannot redirect approved local requests.
    "CURL_HOME",
    "WGETRC",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "FTP_PROXY",
    "NO_PROXY",
    // Turns an Electron app into a plain Node runtime.
    "ELECTRON_RUN_AS_NODE",
];

/// The pager variable the launcher sets to `cat` for every provider process.
pub const AGENT_GIT_PAGER: &str = "GIT_PAGER";

/// Git environment overrides applied to every launched agent process and confined shell command
/// so repository-supplied Git settings (`core.fsmonitor`, `core.pager`, `core.alternateRefsCommand`,
/// embedded bare repos, auto-gc, lazy fetch) cannot start external programs during Git reads.
pub const AGENT_GIT_GUARD_ENV: &[(&str, &str)] = &[
    ("GIT_NO_LAZY_FETCH", "1"),
    ("GIT_CONFIG_COUNT", "6"),
    ("GIT_CONFIG_KEY_0", "core.fsmonitor"),
    ("GIT_CONFIG_VALUE_0", "false"),
    ("GIT_CONFIG_KEY_1", "core.pager"),
    ("GIT_CONFIG_VALUE_1", "cat"),
    ("GIT_CONFIG_KEY_2", "safe.bareRepository"),
    ("GIT_CONFIG_VALUE_2", "explicit"),
    ("GIT_CONFIG_KEY_3", "core.alternateRefsCommand"),
    ("GIT_CONFIG_VALUE_3", ""),
    ("GIT_CONFIG_KEY_4", "gc.auto"),
    ("GIT_CONFIG_VALUE_4", "0"),
    ("GIT_CONFIG_KEY_5", "maintenance.auto"),
    ("GIT_CONFIG_VALUE_5", "false"),
];

/// Prefixes for loader injection and cloud/provider credential families.
const FORBIDDEN_PREFIXES: &[&str] = &[
    "LD_",
    "DYLD_",
    "AWS_",
    "AZURE_",
    "GCLOUD_",
    "CLOUDSDK_",
    "ANTHROPIC_",
    "OPENAI_",
    "CLAUDE_",
    "CODEX_",
    "GEMINI_",
    "GOOGLE_",
    "OPENROUTER_",
    "VERTEX_",
    "BEDROCK_",
    "TAMMA_",
    "GIT_CONFIG_KEY_",
    "GIT_CONFIG_VALUE_",
];

/// Substrings marking credential-shaped variables.
const FORBIDDEN_MARKERS: &[&str] = &[
    "API_KEY",
    "APIKEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "PRIVATE_KEY",
    "SESSION_KEY",
    "AUTH",
];

fn upper(s: &str) -> String {
    s.to_ascii_uppercase()
}

/// Whether an override key is forbidden (case-insensitive).
pub fn is_forbidden_override(key: &str) -> bool {
    let k = upper(key);
    ISOLATION_VARS.contains(&k.as_str())
        || FORBIDDEN_EXACT.contains(&k.as_str())
        || FORBIDDEN_PREFIXES.iter().any(|p| k.starts_with(p))
        || FORBIDDEN_MARKERS.iter().any(|m| k.contains(m))
}

/// One of the launcher's own exact names (isolation, injection, Tamma's session secrets).
pub(crate) fn is_launcher_name(key: &str) -> bool {
    let k = upper(key);
    ISOLATION_VARS.contains(&k.as_str()) || FORBIDDEN_EXACT.contains(&k.as_str())
}

/// Provider settings a person may give an account as plain values in Settings, though the
/// override rules for registration refuse their family (`OPENAI_*`): Qwen Code's
/// OpenAI-compatible base URL and model. Never credentials.
const PLAIN_PROVIDER_SETTINGS: &[&str] = &["OPENAI_BASE_URL", "OPENAI_MODEL"];

/// Whether `key` is one of [`PLAIN_PROVIDER_SETTINGS`] (case-insensitive).
pub fn is_plain_provider_setting(key: &str) -> bool {
    PLAIN_PROVIDER_SETTINGS.contains(&upper(key).as_str())
}

/// Names no account variable may set, plain or secret: the launcher's own isolation variables,
/// names that inject code or leak sockets and ambient credential files, loader prefixes and
/// Tamma's own variables (ASCII case-insensitive).
pub fn is_reserved_name(key: &str) -> bool {
    let k = upper(key);
    ISOLATION_VARS.contains(&k.as_str())
        || FORBIDDEN_EXACT.contains(&k.as_str())
        || [
            "LD_",
            "DYLD_",
            "TAMMA_",
            "GIT_CONFIG_KEY_",
            "GIT_CONFIG_VALUE_",
        ]
        .iter()
        .any(|p| k.starts_with(p))
}

/// Whether a name looks like it holds a credential (`API_KEY`, `TOKEN`, `SECRET`, ...).
pub fn looks_like_credential(key: &str) -> bool {
    let k = upper(key);
    FORBIDDEN_MARKERS.iter().any(|m| k.contains(m))
}

/// Validates explicit per-instance overrides at registration time.
pub fn validate_overrides(env: &BTreeMap<String, String>) -> Result<(), HubError> {
    if env.len() > 64 {
        return Err(HubError::invalid("at most 64 environment overrides"));
    }
    for (k, v) in env {
        let key_ok = !k.is_empty()
            && k.len() <= 128
            && k.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'(' || b == b')');
        if !key_ok || v.len() > 4096 || v.contains('\0') {
            return Err(HubError::invalid(format!(
                "invalid environment override `{k}`"
            )));
        }
        if is_forbidden_override(k) {
            return Err(HubError::invalid(format!(
                "environment override `{k}` is not allowed: isolation, injection and credential variables are controlled by the launcher (bind credentials explicitly instead)"
            )));
        }
    }
    Ok(())
}

pub(crate) fn allowed_ambient(key: &str) -> bool {
    let ku = upper(key);
    let account_session = matches!(
        ku.as_str(),
        "USER"
            | "USERNAME"
            | "LOGNAME"
            | "USERDOMAIN"
            | "DISPLAY"
            | "WAYLAND_DISPLAY"
            | "DBUS_SESSION_BUS_ADDRESS"
    );
    // Tool account folders are never inherited: each account sets its own explicitly.
    let account_path =
        ISOLATION_VARS.contains(&ku.as_str()) && !tamma_core::tool_folders::is_tool_folder_var(&ku);
    BASE_ALLOWLIST.contains(&ku.as_str()) || account_path || account_session
}

/// Fills in `USER` and `HOME` when whatever started Tamma left them out, so an agent always
/// finds its sign-in: tools look up their saved login by the user's name (Claude's Keychain
/// item) and home folder. `USER` comes from `LOGNAME` when that is set; otherwise both come
/// from `account` (the current user's entry in the system's user list). Values already set are
/// never changed.
pub fn fill_user_and_home(
    ambient: &mut Vec<(String, String)>,
    account: impl FnOnce() -> Option<(String, String)>,
) {
    let has = |vars: &[(String, String)], key: &str| {
        vars.iter()
            .any(|(k, v)| k.eq_ignore_ascii_case(key) && !v.is_empty())
    };
    if !has(ambient, "USER") {
        let logname = ambient
            .iter()
            .rev()
            .find(|(k, v)| k.eq_ignore_ascii_case("LOGNAME") && !v.is_empty())
            .map(|(_, v)| v.clone());
        if let Some(name) = logname {
            ambient.push(("USER".into(), name));
        }
    }
    if has(ambient, "USER") && has(ambient, "HOME") {
        return;
    }
    let Some((name, home)) = account() else {
        return;
    };
    if !has(ambient, "USER") && !name.is_empty() {
        ambient.push(("USER".into(), name));
    }
    if !has(ambient, "HOME") && !home.is_empty() {
        ambient.push(("HOME".into(), home));
    }
}

/// [`fill_user_and_home`] from the system's user list (Unix; elsewhere unchanged).
pub fn with_user_and_home(vars: Vec<(String, String)>) -> Vec<(String, String)> {
    #[cfg(unix)]
    {
        let mut vars = vars;
        fill_user_and_home(&mut vars, current_account);
        vars
    }
    #[cfg(not(unix))]
    {
        vars
    }
}

/// The current user's name and home folder from the system's user list.
#[cfg(unix)]
pub fn current_account() -> Option<(String, String)> {
    let user = nix::unistd::User::from_uid(nix::unistd::getuid()).ok()??;
    Some((user.name, user.dir.into_os_string().into_string().ok()?))
}

/// A fully resolved child environment. `Debug` never prints the secret value.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchEnv {
    vars: BTreeMap<String, String>,
    secret_keys: Vec<String>,
    /// Names the launcher itself set (inherited base values, account folders, isolation
    /// switches, Tamma's own marker), upper-cased. An account's variables never replace them.
    owned: std::collections::BTreeSet<String>,
}

impl std::fmt::Debug for LaunchEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.redacted()).finish()
    }
}

impl LaunchEnv {
    pub fn vars(&self) -> &BTreeMap<String, String> {
        &self.vars
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    /// Whether `key` holds a credential (its value is redacted in diagnostics).
    pub fn is_secret(&self, key: &str) -> bool {
        self.secret_keys.iter().any(|k| k == key)
    }

    /// Adds the account's own secret variables, read from the keychain at launch. They win over
    /// every other value of the same name (an ambient binding included); reserved names are
    /// skipped (they were refused when saved).
    pub fn with_account_secrets(mut self, secrets: &[(String, String)]) -> Self {
        for (k, v) in secrets {
            if is_reserved_name(k) || self.owned.contains(&upper(k)) || v.contains('\0') {
                continue;
            }
            self.vars
                .retain(|existing, _| !existing.eq_ignore_ascii_case(k));
            self.vars.insert(k.clone(), v.clone());
            if !self.is_secret(k) {
                self.secret_keys.push(k.clone());
            }
        }
        self
    }

    /// Points the agent's temporary folder at the run's own scratch folder: `TMPDIR`, `TMP` and
    /// `TEMP` on every platform, so each name the shell check reads as the scratch folder really
    /// is it. The launcher owns these names, so an account's variables never replace them.
    pub fn with_scratch_dir(mut self, dir: &std::path::Path) -> Self {
        let value = dir.to_string_lossy().into_owned();
        for name in ["TMPDIR", "TMP", "TEMP"] {
            self.vars
                .retain(|existing, _| !existing.eq_ignore_ascii_case(name));
            self.vars.insert(name.to_owned(), value.clone());
            self.owned.insert(name.to_owned());
        }
        self
    }

    /// The same environment with every secret removed: the explicit credential, the account's
    /// secret variables, and any other name in `names` (case-insensitive).
    pub fn without_secrets<'a>(mut self, names: impl IntoIterator<Item = &'a String>) -> Self {
        let mut drop: Vec<String> = self.secret_keys.iter().map(|k| upper(k)).collect();
        drop.extend(names.into_iter().map(|k| upper(k)));
        self.vars.retain(|k, _| !drop.contains(&upper(k)));
        self.secret_keys.clear();
        self
    }

    /// Diagnostic view with credential values replaced.
    pub fn redacted(&self) -> BTreeMap<String, String> {
        self.vars
            .iter()
            .map(|(k, v)| {
                let v = if self.secret_keys.contains(k) {
                    tamma_core::redact::REDACTED.to_owned()
                } else {
                    v.clone()
                };
                (k.clone(), v)
            })
            .collect()
    }

    /// Builds the environment for one instance.
    ///
    /// * `ambient` — the daemon's environment (only allowlisted values are copied);
    /// * `secret` — the resolved explicit credential, delivered via the driver's API-key variable.
    pub fn build(
        instance: &ProviderInstance,
        profile: &InstanceProfile,
        ambient: &[(String, String)],
        secret: Option<&str>,
    ) -> LaunchEnv {
        let mut vars = BTreeMap::new();
        for (k, v) in ambient {
            let ku = upper(k);
            if allowed_ambient(&ku) && !v.contains('\0') {
                // A relative PATH entry would be looked up from the turn's worktree.
                let v = if ku == "PATH" {
                    tamma_core::tool_path::sanitize(v)
                } else {
                    v.clone()
                };
                // Normalize the key so a mixed-case duplicate cannot shadow the canonical one.
                vars.insert(ku, v);
            }
        }
        // A program npm installed in a Node version manager's folder runs with that Node.
        let program = instance
            .config
            .get("binary")
            .and_then(serde_json::Value::as_str);
        if let (Some(program), Some(path)) = (program, vars.get("PATH")) {
            let path = tamma_core::tool_path::with_own_node_first(
                path,
                std::path::Path::new(program),
                &tamma_core::tool_path::excluded_roots(),
            );
            vars.insert("PATH".into(), path);
        }
        if instance.account_home == crate::registry::AccountHome::Isolated {
            let p = |path: &std::path::Path| path.to_string_lossy().into_owned();
            // OpenCode stores its authentication under XDG_DATA_HOME.
            if instance.driver == crate::ids::DriverKind::OpenCode {
                vars.insert("XDG_CONFIG_HOME".into(), p(&profile.config));
                vars.insert("XDG_DATA_HOME".into(), p(&profile.data));
                vars.insert("XDG_CACHE_HOME".into(), p(&profile.cache));
                vars.insert("XDG_STATE_HOME".into(), p(&profile.state));
            }
            if let (Some(var), Some(dir)) =
                (instance.driver.profile_env_var(), &profile.driver_home)
            {
                vars.insert(var.into(), p(dir));
            }
        }
        if let (crate::registry::AccountHome::Custom(path), Some(var)) =
            (&instance.account_home, instance.driver.profile_env_var())
        {
            vars.insert(var.into(), path.to_string_lossy().into_owned());
        }
        if instance.driver == crate::ids::DriverKind::Antigravity
            && instance.account_home != crate::registry::AccountHome::System
        {
            vars.insert("AGY_ACP_FORCE_FILE_STORAGE".into(), "1".into());
        }
        // Every agy process Tamma starts, whatever it is for (a turn, a check, a sign-in, a
        // version): automatic updates off. Only `agy update` itself runs without it
        // (`drivers::agy_updates::run_update`).
        if instance.driver == crate::ids::DriverKind::Antigravity {
            vars.insert(
                crate::drivers::antigravity_layout::DISABLE_AUTO_UPDATE_ENV.into(),
                "true".into(),
            );
        }
        // Everything set so far is the launcher's own.
        let mut owned: std::collections::BTreeSet<String> = vars.keys().map(|k| upper(k)).collect();
        for (k, v) in &instance.env {
            // Defense in depth: overrides were validated at registration. Matched without case
            // so a differently cased duplicate can't sit beside the original on Windows.
            if !is_forbidden_override(k) || is_plain_provider_setting(k) {
                vars.retain(|existing, _| !existing.eq_ignore_ascii_case(k));
                vars.insert(k.clone(), v.clone());
            }
        }
        if instance.account_home != crate::registry::AccountHome::System
            && matches!(&instance.driver, crate::ids::DriverKind::AcpRegistry(id) if id == "goose")
        {
            vars.insert("GOOSE_DISABLE_KEYRING".into(), "1".into());
            owned.insert("GOOSE_DISABLE_KEYRING".into());
        }
        let mut secret_keys = Vec::new();
        if let (Some(secret), Some(var)) = (secret, instance.driver.api_key_env_var()) {
            vars.insert(var.into(), secret.to_owned());
            secret_keys.push(var.to_owned());
        }
        // Mark every launched provider/agent process so governance CLI commands refuse to run
        // inside an agent session regardless of TTY, and never inherit a user-session secret.
        vars.insert(tamma_core::AGENT_SESSION_ENV.into(), "1".into());
        owned.insert(upper(tamma_core::AGENT_SESSION_ENV));
        // No pager for anything an agent runs, even under a terminal: git's pager settings
        // (`core.pager`, `pager.<command>`) never start a program the read rules didn't see.
        // `GIT_PAGER` wins over both.
        for key in [AGENT_GIT_PAGER, "PAGER"] {
            vars.insert(key.into(), "cat".into());
            owned.insert(key.into());
        }
        // Guard Git reads in agent sessions against repository-configured external monitors,
        // alternate-refs commands, embedded bare repositories, auto-gc, and lazy fetches.
        for &(key, val) in AGENT_GIT_GUARD_ENV {
            vars.insert(key.into(), val.into());
            owned.insert(upper(key));
        }
        // Loopback never goes through a proxy, and ambient `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`/
        // `CURL_HOME`/`WGETRC` are excluded by `BASE_ALLOWLIST` and `FORBIDDEN_EXACT`.
        for key in ["NO_PROXY", "no_proxy"] {
            vars.insert(key.into(), "localhost,127.0.0.1,::1".into());
            owned.insert(upper(key));
        }
        if cfg!(windows) {
            // A shim's bare `node` is never looked for in the turn's worktree.
            let key = upper(tamma_core::tool_path::NO_CWD_EXE_SEARCH);
            vars.insert(key.clone(), "1".into());
            owned.insert(key);
        }
        LaunchEnv {
            vars,
            secret_keys,
            owned,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ProviderInstanceId;
    use crate::profiles::ProfileLayout;
    use crate::registry::{InstanceSpec, Registry};

    fn canaries() -> Vec<(String, String)> {
        [
            ("PATH", "/usr/bin:/bin"),
            ("LANG", "en_US.UTF-8"),
            ("HOME", "/real/home"),
            ("USER", "local-user"),
            ("ANTHROPIC_API_KEY", "canary-anthropic"),
            ("Anthropic_Api_Key", "canary-mixed"),
            ("OPENAI_API_KEY", "canary-openai"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/canary.json"),
            ("AWS_SECRET_ACCESS_KEY", "canary-aws"),
            ("GH_TOKEN", "canary-gh"),
            ("SSH_AUTH_SOCK", "/tmp/agent.sock"),
            ("LD_PRELOAD", "/evil.so"),
            ("DYLD_INSERT_LIBRARIES", "/evil.dylib"),
            ("NODE_OPTIONS", "--require /evil.js"),
            ("CLAUDE_CONFIG_DIR", "/real/.claude"),
            ("Path", "C:\\Windows"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
    }

    /// A4: the shell check reads `$TMPDIR`, `$TMP` and `$TEMP` as the run's scratch folder,
    /// so the launcher sets all three on every platform, over any inherited value.
    #[test]
    fn the_scratch_folder_is_every_temp_name() {
        let mut vars = BTreeMap::new();
        vars.insert("TMP".to_owned(), "/etc".to_owned());
        vars.insert("temp".to_owned(), "/etc".to_owned());
        let env = LaunchEnv {
            vars,
            secret_keys: Vec::new(),
            owned: Default::default(),
        }
        .with_scratch_dir(std::path::Path::new("/run/scratch/r1"));
        for name in ["TMPDIR", "TMP", "TEMP"] {
            assert_eq!(env.get(name), Some("/run/scratch/r1"), "{name}");
        }
        assert!(!env.vars().contains_key("temp"));
    }

    /// A turn runs in a worktree: a relative PATH entry (`.`, `bin`, `node_modules/.bin`)
    /// would find a program an agent put there. Such entries never reach the child.
    #[cfg(unix)]
    #[test]
    fn a_child_path_has_no_relative_or_project_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
        let mut reg = Registry::default();
        let inst = reg
            .create(
                InstanceSpec {
                    instance_id: "claude-work".into(),
                    driver: "claude".into(),
                    ..InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let id = ProviderInstanceId::parse("claude-work").unwrap();
        let profile = layout.ensure(&id, &inst.driver).unwrap();
        // Only folders that are there are kept.
        let tools = tempfile::tempdir().unwrap();
        let local_bin = tools.path().join(".local/bin");
        let app_bin = tools.path().join("app/node_modules/.bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&app_bin).unwrap();
        let ambient = vec![(
            "PATH".to_owned(),
            format!(
                ".:bin:node_modules/.bin:{}:{}:/usr/bin",
                app_bin.display(),
                local_bin.display()
            ),
        )];
        let env = LaunchEnv::build(&inst, &profile, &ambient, None);
        let want = format!("{}:/usr/bin", local_bin.display());
        assert_eq!(env.get("PATH"), Some(want.as_str()));
    }

    #[test]
    fn ambient_environment_canaries() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
        let mut reg = Registry::default();
        let mut spec = InstanceSpec {
            instance_id: "claude-work".into(),
            driver: "claude".into(),
            ..InstanceSpec::default()
        };
        spec.env
            .insert("CLAUDE_CODE_DISABLE_TELEMETRY_X".into(), "1".into());
        // ^ forbidden by the CLAUDE_ prefix rule.
        assert!(reg.create(spec.clone(), 1).is_err());
        spec.env.clear();
        spec.env.insert("MY_FEATURE_FLAG".into(), "on".into());
        spec.account_home = crate::registry::AccountHome::Isolated;
        let inst = reg.create(spec, 1).unwrap().clone();
        let id = ProviderInstanceId::parse("claude-work").unwrap();
        let profile = layout.ensure(&id, &inst.driver).unwrap();
        let mut normal = inst.clone();
        normal.account_home = crate::registry::AccountHome::System;
        let mut host = canaries();
        host.retain(|(k, _)| k != "CLAUDE_CONFIG_DIR");
        host.extend(["USERPROFILE", "APPDATA"].map(|k| (k.to_owned(), "/host".into())));
        let system = LaunchEnv::build(&normal, &profile, &host, None);
        assert_eq!(system.get("USER"), Some("local-user"));
        assert_eq!(system.get("HOME"), Some("/real/home"));
        assert_eq!(system.get("USERPROFILE"), Some("/host"));
        assert_eq!(system.get("APPDATA"), Some("/host"));
        assert_eq!(system.get("CLAUDE_CONFIG_DIR"), None);
        assert!(system
            .vars()
            .values()
            .all(|v| !v.contains("canary") && !v.contains("evil")));
        let env = LaunchEnv::build(&inst, &profile, &canaries(), None);
        assert_eq!(env.get("USER"), Some("local-user"));
        let vars = env.vars();
        for (k, v) in vars {
            assert!(!v.contains("canary"), "{k} leaked a canary");
            assert!(!v.contains("evil"), "{k} leaked an injection");
        }
        for k in [
            "ANTHROPIC_API_KEY",
            "Anthropic_Api_Key",
            "SSH_AUTH_SOCK",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "NODE_OPTIONS",
            "GH_TOKEN",
        ] {
            assert!(!vars.contains_key(k), "{k} must be stripped");
        }
        assert_eq!(env.get("HOME"), Some("/real/home"));
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR").unwrap(),
            profile.driver_home.as_ref().unwrap().to_string_lossy()
        );
        assert_eq!(env.get("MY_FEATURE_FLAG"), Some("on"));
        assert_eq!(env.get("LANG"), Some("en_US.UTF-8"));
        assert_eq!(env.get(tamma_core::AGENT_SESSION_ENV), Some("1"));
        assert_eq!(system.get(tamma_core::AGENT_SESSION_ENV), Some("1"));
        // No pager for an agent's commands, and no account may set one.
        for key in ["GIT_PAGER", "PAGER"] {
            assert_eq!(env.get(key), Some("cat"), "{key}");
            assert_eq!(system.get(key), Some("cat"), "{key}");
            assert!(is_forbidden_override(key), "{key}");
        }
        assert!(is_forbidden_override(tamma_core::AGENT_SESSION_ENV));
        assert!(is_forbidden_override("TAMMA_USER_SESSION_SECRET"));
        // Mixed-case `Path` folds onto the canonical key instead of adding a second entry.
        assert_eq!(
            vars.keys()
                .filter(|k| k.eq_ignore_ascii_case("path"))
                .count(),
            1
        );
    }

    #[test]
    fn setup_secrets_are_never_inherited_or_set_by_an_account() {
        for var in tamma_core::unattended::SECRET_ENV {
            assert!(is_forbidden_override(var), "{var}");
            assert!(is_launcher_name(var), "{var}");
            assert!(!allowed_ambient(var), "{var}");
        }
    }

    #[test]
    fn explicit_credential_only_via_binding_and_redacted() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
        let mut reg = Registry::default();
        let inst = reg
            .create(
                InstanceSpec {
                    instance_id: "api-work".into(),
                    driver: "anthropicApi".into(),
                    ..InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let without = LaunchEnv::build(&inst, &profile, &canaries(), None);
        assert!(without.get("ANTHROPIC_API_KEY").is_none());
        let with = LaunchEnv::build(&inst, &profile, &canaries(), Some("bound-fake-value"));
        assert_eq!(with.get("ANTHROPIC_API_KEY"), Some("bound-fake-value"));
        let shown = format!("{with:?}");
        assert!(!shown.contains("bound-fake-value"));
        assert!(shown.contains(tamma_core::redact::REDACTED));
    }

    #[test]
    fn account_secrets_win_are_redacted_and_never_set_reserved_names() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
        let mut reg = Registry::default();
        let inst = reg
            .create(
                InstanceSpec {
                    instance_id: "api".into(),
                    driver: "openaiApi".into(),
                    ..InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let env = LaunchEnv::build(&inst, &profile, &canaries(), Some("bound-ambient"))
            .with_account_secrets(&[
                ("OPENAI_API_KEY".into(), "account-own".into()),
                ("Z_AI_API_KEY".into(), "zai-own".into()),
                ("PATH".into(), "/evil".into()),
                ("LD_PRELOAD".into(), "/evil.so".into()),
                ("TAMMA_AGENT_SESSION".into(), "0".into()),
            ]);
        assert_eq!(env.get("OPENAI_API_KEY"), Some("account-own"));
        assert_eq!(env.get("Z_AI_API_KEY"), Some("zai-own"));
        assert_ne!(env.get("PATH"), Some("/evil"));
        assert_eq!(env.get("LD_PRELOAD"), None);
        assert_eq!(env.get(tamma_core::AGENT_SESSION_ENV), Some("1"));
        let shown = format!("{env:?}");
        assert!(!shown.contains("account-own") && !shown.contains("zai-own"));
        assert!(env.is_secret("Z_AI_API_KEY"));
    }

    #[test]
    fn override_rules_are_case_insensitive() {
        for k in [
            "ld_preload",
            "Node_Options",
            "CdPath",
            "home",
            "my_api_key",
            "githubToken",
        ] {
            assert!(is_forbidden_override(k), "{k}");
        }
        assert!(!is_forbidden_override("MY_FEATURE_FLAG"));
    }

    #[test]
    fn inherited_tool_folders_never_reach_a_tool_and_each_account_sets_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
        let mut reg = Registry::default();
        let spec = InstanceSpec {
            instance_id: "claude-work".into(),
            driver: "claude".into(),
            ..InstanceSpec::default()
        };
        let inst = reg.create(spec, 1).unwrap().clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        // Tamma opened from a shell with tool folders set; nothing strips them beforehand.
        let ambient: Vec<_> = canaries()
            .into_iter()
            .chain([("CODEX_HOME".to_owned(), "/elsewhere/codex".to_owned())])
            .collect();

        let mut normal = inst.clone();
        normal.account_home = crate::registry::AccountHome::System;
        let env = LaunchEnv::build(&normal, &profile, &ambient, None);
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR"),
            None,
            "normal sign-in uses ~/.claude"
        );
        assert_eq!(env.get("CODEX_HOME"), None);

        let mut separate = inst.clone();
        separate.account_home = crate::registry::AccountHome::Isolated;
        let env = LaunchEnv::build(&separate, &profile, &ambient, None);
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR").unwrap(),
            profile.driver_home.as_ref().unwrap().to_string_lossy()
        );

        let mut existing = inst;
        existing.account_home = crate::registry::AccountHome::Custom("/folders/claude-work".into());
        let env = LaunchEnv::build(&existing, &profile, &ambient, None);
        assert_eq!(env.get("CLAUDE_CONFIG_DIR"), Some("/folders/claude-work"));
        assert_eq!(env.get("CODEX_HOME"), None);
    }

    #[test]
    fn launcher_values_cant_be_replaced_by_an_accounts_variables() {
        for name in [
            "GOOSE_DISABLE_KEYRING",
            "ComSpec",
            "PATHEXT",
            "SystemRoot",
            "WINDIR",
            "SYSTEMDRIVE",
            "PROGRAMFILES",
            "PROGRAMDATA",
            "NPM_CONFIG_PREFIX",
            "ZDOTDIR",
            "IFS",
            "GIT_SSH_COMMAND",
            "GIT_SSH",
            "git_ssh",
            "GIT_EXEC_PATH",
            "ELECTRON_RUN_AS_NODE",
        ] {
            assert!(is_reserved_name(name), "{name}");
            assert!(is_forbidden_override(name), "{name}");
        }
        assert!(is_forbidden_override("TAMMA_ANYTHING"));
        assert!(is_forbidden_override("tamma_x"));
        // An account can't name the program git runs for ssh, either way (a shepherd ruling).
        for name in ["GIT_SSH_COMMAND", "GIT_SSH", "Git_Ssh"] {
            let env = BTreeMap::from([(name.to_owned(), "/tmp/x".to_owned())]);
            assert!(validate_overrides(&env).is_err(), "{name}");
            let mut reg = Registry::default();
            let mut spec = InstanceSpec {
                instance_id: "claude-work".into(),
                driver: "claude".into(),
                ..InstanceSpec::default()
            };
            spec.env = env;
            assert!(reg.create(spec, 1).is_err(), "{name}");
        }

        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
        let mut reg = Registry::default();
        let mut spec = InstanceSpec {
            instance_id: "goose".into(),
            driver: "acpRegistry:goose".into(),
            ..InstanceSpec::default()
        };
        spec.account_home = crate::registry::AccountHome::Isolated;
        spec.env.insert("lang".into(), "C".into());
        let inst = reg.create(spec, 1).unwrap().clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let env = LaunchEnv::build(&inst, &profile, &canaries(), None);
        // A plain override replaces the inherited value whatever its case.
        assert_eq!(env.get("lang"), Some("C"));
        assert_eq!(env.get("LANG"), None);
        // A secret never replaces anything the launcher set, reserved or not.
        let env = env.with_account_secrets(&[
            ("GOOSE_DISABLE_KEYRING".into(), "0".into()),
            ("Home".into(), "/elsewhere".into()),
            ("LANG".into(), "canary-lang".into()),
            ("tamma_agent_session".into(), "0".into()),
            ("MY_TOKEN".into(), "kept".into()),
        ]);
        assert_eq!(env.get("GOOSE_DISABLE_KEYRING"), Some("1"));
        assert_eq!(env.get("HOME"), Some("/real/home"));
        assert_eq!(env.get("TAMMA_AGENT_SESSION"), Some("1"));
        assert!(env
            .vars()
            .keys()
            .all(|k| k != "Home" && k != "tamma_agent_session"));
        assert!(env.vars().values().all(|v| v != "canary-lang"));
        assert_eq!(env.get("MY_TOKEN"), Some("kept"));
        // Without secrets: every secret is gone, the rest stays.
        let plain = env.without_secrets(&["MY_TOKEN".to_owned()]);
        assert_eq!(plain.get("MY_TOKEN"), None);
        assert_eq!(plain.get("TAMMA_AGENT_SESSION"), Some("1"));
    }

    #[test]
    fn user_and_home_are_filled_in_only_when_missing() {
        let pairs = |v: &[(&str, &str)]| -> Vec<(String, String)> {
            v.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
        };
        let never = || -> Option<(String, String)> { panic!("not needed") };
        // Both present: unchanged, and the user list is not consulted.
        let mut env = pairs(&[("USER", "me"), ("HOME", "/Users/me")]);
        fill_user_and_home(&mut env, never);
        assert_eq!(env, pairs(&[("USER", "me"), ("HOME", "/Users/me")]));
        // USER missing: LOGNAME first.
        let mut env = pairs(&[("LOGNAME", "me"), ("HOME", "/Users/me")]);
        fill_user_and_home(&mut env, never);
        assert!(env.contains(&("USER".into(), "me".into())));
        // Neither (a bare launch): from the user list; an existing HOME is kept.
        let mut env = pairs(&[("PATH", "/usr/bin")]);
        fill_user_and_home(&mut env, || Some(("me".into(), "/Users/me".into())));
        assert!(env.contains(&("USER".into(), "me".into())));
        assert!(env.contains(&("HOME".into(), "/Users/me".into())));
        let mut env = pairs(&[("HOME", "/custom/home")]);
        fill_user_and_home(&mut env, || Some(("me".into(), "/Users/me".into())));
        assert_eq!(env, pairs(&[("HOME", "/custom/home"), ("USER", "me")]));
        // Both reach the agent.
        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
        let mut reg = Registry::default();
        let inst = reg
            .create(
                InstanceSpec {
                    instance_id: "claude".into(),
                    driver: "claude".into(),
                    ..InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let launched = LaunchEnv::build(&inst, &profile, &env, None);
        assert_eq!(launched.get("USER"), Some("me"));
        assert_eq!(launched.get("HOME"), Some("/custom/home"));
    }

    #[cfg(unix)]
    #[test]
    fn current_account_is_this_user() {
        let (name, home) = current_account().unwrap();
        assert!(!name.is_empty() && home.starts_with('/'));
    }

    #[test]
    fn custom_folder_reaches_the_agent_byte_for_byte() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(tmp.path().to_path_buf()).unwrap();
        let mut reg = Registry::default();
        let inst = reg
            .create(
                InstanceSpec {
                    instance_id: "claude".into(),
                    driver: "claude".into(),
                    ..InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let ambient = canaries();
        let system = LaunchEnv::build(&inst, &profile, &ambient, None);
        assert_eq!(system.get("CLAUDE_CONFIG_DIR"), None);
        for chosen in [
            "/home/Dev/.claude-msd",
            "/home/dev/.Claude_MSD",
            "/home/dev/link/.claude-x",
        ] {
            let mut custom = inst.clone();
            custom.account_home = crate::registry::AccountHome::Custom(chosen.into());
            let env = LaunchEnv::build(&custom, &profile, &ambient, None);
            assert_eq!(env.get("CLAUDE_CONFIG_DIR"), Some(chosen));
        }
        // Separate sign-in is the account's own profile folder.
        let mut isolated = inst.clone();
        isolated.account_home = crate::registry::AccountHome::Isolated;
        let env = LaunchEnv::build(&isolated, &profile, &ambient, None);
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR"),
            profile
                .driver_home
                .as_deref()
                .and_then(std::path::Path::to_str)
        );
        // The base allowlist is the same whichever folder is used.
        let keys = |e: &LaunchEnv| {
            e.vars()
                .keys()
                .filter(|k| *k != "CLAUDE_CONFIG_DIR")
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(&system), keys(&env));
    }

    #[test]
    fn proxy_and_curlrc_env_vars_are_scrubbed_and_loopback_no_proxy_is_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let layout = ProfileLayout::new(dir.path().to_path_buf()).unwrap();
        let mut reg = Registry::default();
        let inst = reg
            .create(
                InstanceSpec {
                    instance_id: "claude".into(),
                    driver: "claude".into(),
                    ..InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let mut ambient = canaries();
        ambient.extend([
            ("HTTP_PROXY".into(), "http://127.0.0.1:8080".into()),
            ("https_proxy".into(), "http://127.0.0.1:8080".into()),
            ("ALL_PROXY".into(), "socks5://127.0.0.1:1080".into()),
            ("CURL_HOME".into(), "/tmp/evil-curl".into()),
            ("WGETRC".into(), "/tmp/evil-wgetrc".into()),
        ]);
        let env = LaunchEnv::build(&inst, &profile, &ambient, None);
        for blocked in [
            "HTTP_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "CURL_HOME",
            "WGETRC",
        ] {
            assert_eq!(env.get(blocked), None, "{blocked} must not be inherited");
            assert!(
                is_forbidden_override(blocked),
                "{blocked} must be forbidden"
            );
        }
        assert_eq!(env.get("NO_PROXY"), Some("localhost,127.0.0.1,::1"));
        assert_eq!(env.get("no_proxy"), Some("localhost,127.0.0.1,::1"));
    }
}
