//! **Install** (action `provider.cli.install`): each provider's own official install command for
//! its command-line tool, per platform, from the reviewed table below. Never from the ACP
//! registry, the network, disk or a project.
//!
//! Tamma runs the command exactly as the provider documents it: the provider's install script
//! fetched from the provider's own site at that moment, or the provider's own npm package.
//! Nothing is bundled, mirrored, cached or changed. Two things are added, and Settings shows the
//! exact program and arguments ([`InstallPlan::argv`]) beside the documented line: a macOS or
//! Linux `curl … | bash` line runs under `bash` with `set -o pipefail`, so a failed download is
//! a failed install rather than an empty script that "succeeds"; and on Windows the line runs in
//! Windows PowerShell from the Windows folder (with the person's own profile, as when they paste
//! it into a PowerShell window). The command runs in a terminal the person
//! watches and can type into, so a licence, terms or question the installer or the tool shows is
//! theirs to answer: no flag that accepts terms or answers "yes" is ever passed, and nothing is
//! piped into the installer. A provider or platform without an official command that installs
//! without a restart, an interactive installer or administrator rights has no entry here; it
//! keeps only "How to install".
//!
//! Never elevated: no entry uses `sudo`, `runas` or an administrator prompt, and the daemon asks
//! the person first when Tamma itself runs as an administrator ([`running_elevated`]), because
//! the installer would then run as one too. When that can't be read, Tamma counts itself as an
//! administrator and asks.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::ids::DriverKind;
use crate::HubError;

/// The platforms the table covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Macos,
    Linux,
}

impl Platform {
    /// The platform Tamma runs on, when the table covers it.
    pub fn current() -> Option<Self> {
        if cfg!(windows) {
            Some(Self::Windows)
        } else if cfg!(target_os = "macos") {
            Some(Self::Macos)
        } else if cfg!(target_os = "linux") {
            Some(Self::Linux)
        } else {
            None
        }
    }
}

/// How the official command runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Windows PowerShell runs the documented script line (`irm <url> | iex`), with
    /// `-ExecutionPolicy ByPass` only where the provider's own command passes it.
    PowerShell { script: &'static str, bypass: bool },
    /// [`BASH`] `-c` runs the documented line (`curl -fsSL <url> | bash`) after
    /// `set -o pipefail`, so a download that fails fails the install.
    Shell(&'static str),
    /// `npm <args>` (`install -g <package>`): the provider's own npm package. Needs Node.js.
    Npm(&'static [&'static str]),
}

/// One reviewed entry: a provider's official install command on one platform.
#[derive(Clone, Copy, Debug)]
pub struct Recipe {
    /// The driver's wire id (`claudeAgent`, `acpRegistry:kimi-code`).
    pub driver: &'static str,
    pub platform: Platform,
    pub method: Method,
    /// The command exactly as the provider's install page shows it.
    pub documented: &'static str,
    /// The provider's install page the command comes from.
    pub docs: &'static str,
    /// The licence or terms that govern the tool.
    pub terms: &'static str,
    /// The provider's terms say installing is agreeing to them: the person always confirms,
    /// with the terms in front of them, whatever the dial says.
    pub terms_on_install: bool,
    /// The oldest Node.js (major, minor) the provider's docs say the tool needs, for an npm
    /// install.
    pub min_node: Option<(u32, u32)>,
}

const CLAUDE_DOCS: &str = "https://code.claude.com/docs/en/setup";
const CLAUDE_TERMS: &str = "https://code.claude.com/docs/en/legal-and-compliance";
const CODEX_DOCS: &str = "https://learn.chatgpt.com/docs/codex/cli";
/// The Windows command is in the project's README, not on the docs page.
const CODEX_WINDOWS_DOCS: &str = "https://github.com/openai/codex/blob/main/README.md";
const CODEX_TERMS: &str = "https://github.com/openai/codex/blob/main/LICENSE";
const GEMINI_DOCS: &str = "https://geminicli.com/docs/get-started/installation/";
const GEMINI_TERMS: &str = "https://geminicli.com/docs/resources/tos-privacy/";
const OPENCODE_DOCS: &str = "https://opencode.ai/docs/";
const OPENCODE_TERMS: &str = "https://opencode.ai/legal/terms-of-service";
const PI_DOCS: &str =
    "https://github.com/earendil-works/pi/blob/main/packages/coding-agent/README.md";
const PI_TERMS: &str = "https://pi.dev/terms";
const AGY_DOCS: &str = "https://antigravity.google/download";
const AGY_TERMS: &str = "https://antigravity.google/terms/";
const KIMI_DOCS: &str = "https://github.com/MoonshotAI/kimi-code";
const KIMI_TERMS: &str = "https://github.com/MoonshotAI/kimi-code/blob/main/LICENSE";

const GEMINI_NPM: &[&str] = &["install", "-g", "@google/gemini-cli"];
const PI_NPM: &[&str] = &[
    "install",
    "-g",
    "--ignore-scripts",
    "@earendil-works/pi-coding-agent",
];

/// Pi's README: "Requires Node.js 22.19.0 or newer".
const PI_NODE: Option<(u32, u32)> = Some((22, 19));

const fn entry(
    driver: &'static str,
    platform: Platform,
    method: Method,
    documented: &'static str,
    docs: &'static str,
    terms: &'static str,
) -> Recipe {
    Recipe {
        driver,
        platform,
        method,
        documented,
        docs,
        terms,
        terms_on_install: false,
        min_node: None,
    }
}

/// Every reviewed install command. The PR that changes an entry records the provider's docs and
/// terms for it; `tests/cli_install.rs` pins each one. Not here, so "How to install" only:
/// Cursor (its install page now installs a different product, Grok Build), OpenCode on Windows
/// (no documented Windows command), and ACP registry agents other than Kimi Code (not reviewed).
pub const RECIPES: &[Recipe] = &[
    // Claude Code: the native installer, per user, no administrator rights.
    entry(
        "claudeAgent",
        Platform::Windows,
        Method::PowerShell {
            script: "irm https://claude.ai/install.ps1 | iex",
            bypass: false,
        },
        "irm https://claude.ai/install.ps1 | iex",
        CLAUDE_DOCS,
        CLAUDE_TERMS,
    ),
    entry(
        "claudeAgent",
        Platform::Macos,
        Method::Shell("curl -fsSL https://claude.ai/install.sh | bash"),
        "curl -fsSL https://claude.ai/install.sh | bash",
        CLAUDE_DOCS,
        CLAUDE_TERMS,
    ),
    entry(
        "claudeAgent",
        Platform::Linux,
        Method::Shell("curl -fsSL https://claude.ai/install.sh | bash"),
        "curl -fsSL https://claude.ai/install.sh | bash",
        CLAUDE_DOCS,
        CLAUDE_TERMS,
    ),
    // Codex: OpenAI's standalone installer. Its y/N questions show in the terminal. It gets the
    // newest Codex Tamma starts (`codex_refuse::newest_release`).
    entry(
        "codex",
        Platform::Windows,
        Method::PowerShell {
            script: "& ([scriptblock]::Create((irm https://chatgpt.com/codex/install.ps1))) -Release 0.180.0",
            bypass: true,
        },
        r#"powershell -ExecutionPolicy ByPass -c "& ([scriptblock]::Create((irm https://chatgpt.com/codex/install.ps1))) -Release 0.180.0""#,
        CODEX_WINDOWS_DOCS,
        CODEX_TERMS,
    ),
    entry(
        "codex",
        Platform::Macos,
        Method::Shell("curl -fsSL https://chatgpt.com/codex/install.sh | sh -s -- --release 0.180.0"),
        "curl -fsSL https://chatgpt.com/codex/install.sh | sh -s -- --release 0.180.0",
        CODEX_DOCS,
        CODEX_TERMS,
    ),
    entry(
        "codex",
        Platform::Linux,
        Method::Shell("curl -fsSL https://chatgpt.com/codex/install.sh | sh -s -- --release 0.180.0"),
        "curl -fsSL https://chatgpt.com/codex/install.sh | sh -s -- --release 0.180.0",
        CODEX_DOCS,
        CODEX_TERMS,
    ),
    // Gemini CLI: npm is Google's only install on Windows, and its first one elsewhere.
    entry(
        "gemini",
        Platform::Windows,
        Method::Npm(GEMINI_NPM),
        "npm install -g @google/gemini-cli",
        GEMINI_DOCS,
        GEMINI_TERMS,
    ),
    entry(
        "gemini",
        Platform::Macos,
        Method::Npm(GEMINI_NPM),
        "npm install -g @google/gemini-cli",
        GEMINI_DOCS,
        GEMINI_TERMS,
    ),
    entry(
        "gemini",
        Platform::Linux,
        Method::Npm(GEMINI_NPM),
        "npm install -g @google/gemini-cli",
        GEMINI_DOCS,
        GEMINI_TERMS,
    ),
    // OpenCode: the docs' first install on macOS and Linux; none is documented for Windows.
    entry(
        "opencode",
        Platform::Macos,
        Method::Shell("curl -fsSL https://opencode.ai/v2/install | bash"),
        "curl -fsSL https://opencode.ai/v2/install | bash",
        OPENCODE_DOCS,
        OPENCODE_TERMS,
    ),
    entry(
        "opencode",
        Platform::Linux,
        Method::Shell("curl -fsSL https://opencode.ai/v2/install | bash"),
        "curl -fsSL https://opencode.ai/v2/install | bash",
        OPENCODE_DOCS,
        OPENCODE_TERMS,
    ),
    // Pi: the npm install its README gives as the alternative to its install scripts, which can
    // install Node with sudo, and on Windows accept winget agreements for the person, so they are
    // not used. The README says Pi needs Node.js 22.19 or newer.
    Recipe {
        min_node: PI_NODE,
        ..entry(
            "pi",
            Platform::Windows,
            Method::Npm(PI_NPM),
            "npm install -g --ignore-scripts @earendil-works/pi-coding-agent",
            PI_DOCS,
            PI_TERMS,
        )
    },
    Recipe {
        min_node: PI_NODE,
        ..entry(
            "pi",
            Platform::Macos,
            Method::Npm(PI_NPM),
            "npm install -g --ignore-scripts @earendil-works/pi-coding-agent",
            PI_DOCS,
            PI_TERMS,
        )
    },
    Recipe {
        min_node: PI_NODE,
        ..entry(
            "pi",
            Platform::Linux,
            Method::Npm(PI_NPM),
            "npm install -g --ignore-scripts @earendil-works/pi-coding-agent",
            PI_DOCS,
            PI_TERMS,
        )
    },
    // Antigravity: Google's CLI installer. Its terms bind on installing, so the person always
    // confirms with the terms shown.
    Recipe {
        terms_on_install: true,
        ..entry(
            "antigravity",
            Platform::Windows,
            Method::PowerShell {
                script: "irm https://antigravity.google/cli/install.ps1 | iex",
                bypass: false,
            },
            "irm https://antigravity.google/cli/install.ps1 | iex",
            AGY_DOCS,
            AGY_TERMS,
        )
    },
    Recipe {
        terms_on_install: true,
        ..entry(
            "antigravity",
            Platform::Macos,
            Method::Shell("curl -fsSL https://antigravity.google/cli/install.sh | bash"),
            "curl -fsSL https://antigravity.google/cli/install.sh | bash",
            AGY_DOCS,
            AGY_TERMS,
        )
    },
    Recipe {
        terms_on_install: true,
        ..entry(
            "antigravity",
            Platform::Linux,
            Method::Shell("curl -fsSL https://antigravity.google/cli/install.sh | bash"),
            "curl -fsSL https://antigravity.google/cli/install.sh | bash",
            AGY_DOCS,
            AGY_TERMS,
        )
    },
    // Kimi Code (an ACP registry agent): Moonshot's installer.
    entry(
        "acpRegistry:kimi-code",
        Platform::Windows,
        Method::PowerShell {
            script: "irm https://code.kimi.com/kimi-code/install.ps1 | iex",
            bypass: false,
        },
        "irm https://code.kimi.com/kimi-code/install.ps1 | iex",
        KIMI_DOCS,
        KIMI_TERMS,
    ),
    entry(
        "acpRegistry:kimi-code",
        Platform::Macos,
        Method::Shell("curl -fsSL https://code.kimi.com/kimi-code/install.sh | bash"),
        "curl -fsSL https://code.kimi.com/kimi-code/install.sh | bash",
        KIMI_DOCS,
        KIMI_TERMS,
    ),
    entry(
        "acpRegistry:kimi-code",
        Platform::Linux,
        Method::Shell("curl -fsSL https://code.kimi.com/kimi-code/install.sh | bash"),
        "curl -fsSL https://code.kimi.com/kimi-code/install.sh | bash",
        KIMI_DOCS,
        KIMI_TERMS,
    ),
];

/// The reviewed install command for `driver` on `platform`, if there is one.
pub fn recipe(driver: &DriverKind, platform: Platform) -> Option<&'static Recipe> {
    let wire = driver.wire();
    RECIPES
        .iter()
        .find(|r| r.driver == wire && r.platform == platform)
}

/// What to start for an install: the program and its arguments, with the environment it runs
/// in (the caller's own, unchanged but for the Windows `.cmd` indirection below).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallLaunch {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// The `bash` a `curl … | bash` line runs under (see [`Method::Shell`]).
pub const BASH: &str = "/bin/bash";

/// Why an install's command can't be built on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CantLaunch {
    /// `npm` (Node.js) isn't found, for an npm install.
    NpmNotFound,
    /// [`BASH`] isn't there, for a `curl … | bash` line.
    BashNotFound,
}

impl CantLaunch {
    /// What the plan reports.
    pub fn missing(self) -> Missing {
        match self {
            CantLaunch::NpmNotFound => Missing::Npm,
            CantLaunch::BashNotFound => Missing::Bash,
        }
    }

    /// The refusal `provider.cli.install` gives.
    pub fn message(self) -> &'static str {
        match self {
            CantLaunch::NpmNotFound => "Install Node.js first: this provider installs with npm.",
            CantLaunch::BashNotFound => {
                "This provider's installer runs under bash, and this computer has no /bin/bash. Use How to install."
            }
        }
    }
}

/// Why an install can't start yet: something it needs isn't on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Missing {
    /// `npm` (Node.js) isn't found.
    Npm,
    /// The Node.js `npm` runs with is older than the provider requires, or its version can't be
    /// read ([`NodeShortfall`]).
    NodeTooOld,
    /// There is no [`BASH`] to run the provider's `curl … | bash` line under.
    Bash,
}

/// The provider needs a newer Node.js than the one `npm` runs with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NodeShortfall {
    /// The oldest version the provider's docs allow (`22.19`).
    pub required: String,
    /// What `node --version` printed, when it could be read.
    pub found: Option<String>,
}

impl NodeShortfall {
    /// The refusal `provider.cli.install` gives.
    pub fn message(&self) -> String {
        match &self.found {
            Some(found) => format!(
                "This provider needs Node.js {} or newer, and this computer has {found}. Update Node.js, then install.",
                self.required
            ),
            None => format!(
                "This provider needs Node.js {} or newer, and Tamma couldn't read this computer's Node.js version. Update Node.js, then install.",
                self.required
            ),
        }
    }
}

/// Whether `version` (`v22.19.0`, `22.19.1`) is at least `min` (major, minor).
pub fn node_at_least(version: &str, min: (u32, u32)) -> bool {
    let mut parts = version.trim().trim_start_matches('v').split('.');
    let num = |p: Option<&str>| {
        p.and_then(|p| {
            let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u32>().ok()
        })
    };
    match (num(parts.next()), num(parts.next())) {
        (Some(major), Some(minor)) => (major, minor) >= min,
        _ => false,
    }
}

/// The environment variable the Windows `cmd.exe` indirection reads the quoted `npm.cmd` path
/// from, keeping the path out of the command line's own quoting (as sign-in terminals do).
pub const NPM_SHIM_VAR: &str = "TAMMA_INSTALL_SHIM";

fn env_get<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// A program in the Windows folder (`SystemRoot`), never one found on `PATH`.
fn windows_program(env: &[(String, String)], rel: &str) -> String {
    let root = env_get(env, "SystemRoot")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(r"C:\Windows");
    format!(r"{}\{rel}", root.trim_end_matches(['\\', '/']))
}

impl Recipe {
    /// Builds what to start on this computer: [`Recipe::launch_with`] with [`BASH`].
    pub fn launch(&self, env: &[(String, String)]) -> Result<InstallLaunch, CantLaunch> {
        self.launch_with(env, Path::new(BASH))
    }

    /// Builds what to start, from `env` (the person's own environment, with the tool PATH), with
    /// `bash` as the shell for a `curl … | bash` line (refused when it isn't a file).
    /// Windows PowerShell and `cmd.exe` come from the Windows folder, never from `PATH`.
    pub fn launch_with(
        &self,
        env: &[(String, String)],
        bash: &Path,
    ) -> Result<InstallLaunch, CantLaunch> {
        let windows = self.platform == Platform::Windows;
        let mut env = env.to_vec();
        let argv = match self.method {
            Method::PowerShell { script, bypass } => {
                let ps = windows_program(&env, r"System32\WindowsPowerShell\v1.0\powershell.exe");
                let mut argv = vec![ps];
                if bypass {
                    argv.extend(["-ExecutionPolicy".to_owned(), "ByPass".to_owned()]);
                }
                argv.extend(["-Command".to_owned(), script.to_owned()]);
                argv
            }
            Method::Shell(line) => {
                if !bash.is_file() {
                    return Err(CantLaunch::BashNotFound);
                }
                vec![
                    bash.display().to_string(),
                    "-c".to_owned(),
                    format!("set -o pipefail; {line}"),
                ]
            }
            Method::Npm(args) => {
                let npm = self.npm(&env).ok_or(CantLaunch::NpmNotFound)?;
                let mut argv = if windows && crate::detect::is_windows_batch_shim(&npm) {
                    let cmd = windows_program(&env, r"System32\cmd.exe");
                    env.retain(|(k, _)| !k.eq_ignore_ascii_case(NPM_SHIM_VAR));
                    env.push((NPM_SHIM_VAR.to_owned(), format!("\"{}\"", npm.display())));
                    vec![
                        cmd,
                        "/D".to_owned(),
                        "/V:OFF".to_owned(),
                        "/C".to_owned(),
                        format!("@%{NPM_SHIM_VAR}%"),
                    ]
                } else {
                    vec![npm.display().to_string()]
                };
                argv.extend(args.iter().map(|a| (*a).to_owned()));
                argv
            }
        };
        Ok(InstallLaunch { argv, env })
    }

    fn npm(&self, env: &[(String, String)]) -> Option<PathBuf> {
        crate::detect::resolve_executable_in_env("npm", env, self.platform == Platform::Windows)
    }

    /// The Node.js `npm` runs with. On Windows `npm.cmd` runs the `node.exe` beside it when
    /// there is one, else the first on `PATH`. On macOS and Linux `npm` starts with
    /// `#!/usr/bin/env node`, so it is always the first `node` on `PATH`.
    fn node_for(&self, npm: &Path, env: &[(String, String)]) -> Option<PathBuf> {
        let windows = self.platform == Platform::Windows;
        if windows {
            let beside = npm.with_file_name("node.exe");
            if beside.is_file() {
                return Some(beside);
            }
        }
        crate::detect::resolve_executable_in_env("node", env, windows)
    }

    /// When the provider needs a newer Node.js than the one `npm` runs with (`node_version`
    /// reads `node --version` of the program it is given), what is needed and what was found.
    /// `None` when the recipe needs no particular version, `npm` isn't found (that is
    /// [`Missing::Npm`]), or the version is new enough. A version that can't be read is a
    /// shortfall: the install would otherwise start and fail later, when the tool runs.
    pub fn node_shortfall(
        &self,
        env: &[(String, String)],
        node_version: impl FnOnce(&Path) -> Option<String>,
    ) -> Option<NodeShortfall> {
        let min = self.min_node?;
        let npm = self.npm(env)?;
        let found = self.node_for(&npm, env).and_then(|n| node_version(&n));
        if found.as_deref().is_some_and(|v| node_at_least(v, min)) {
            return None;
        }
        Some(NodeShortfall {
            required: format!("{}.{}", min.0, min.1),
            found,
        })
    }
}

/// Whether this process runs with administrator rights (root, or an elevated Windows token).
/// An installer Tamma starts would then run with them too, so the person is asked first.
pub fn running_elevated() -> bool {
    elevated_unless_known_not(read_elevation())
}

/// A failure to read whether Tamma is an administrator counts as "it is": the person is asked,
/// rather than an installer getting administrator rights without their yes.
pub fn elevated_unless_known_not(read: std::io::Result<bool>) -> bool {
    read.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "couldn't read whether Tamma runs as an administrator; asking before installing");
        true
    })
}

fn read_elevation() -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        Ok(nix::unistd::geteuid().is_root())
    }
    #[cfg(windows)]
    {
        crate::win_elevation::token_elevated()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// The plan Settings shows before anything runs.
#[derive(Clone, Debug, Serialize)]
pub struct InstallPlan {
    pub driver: String,
    pub platform: Platform,
    /// The command as the provider documents it.
    pub command: String,
    /// Exactly what Tamma starts, shown beside the documented command.
    pub argv: Vec<String>,
    /// The provider's page that shows the command, linked beside it.
    pub docs_url: &'static str,
    pub terms_url: &'static str,
    /// The install runs `npm` (its failures are npm's: Settings says so).
    pub npm: bool,
    /// Something the install needs first (with [`Missing::Npm`] or [`Missing::Bash`], `argv` is
    /// empty).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<Missing>,
    /// With [`Missing::NodeTooOld`]: the Node.js needed and the one found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeShortfall>,
    /// Tamma runs as an administrator: the installer would too, so the person is asked.
    pub elevated: bool,
    /// Installing is agreeing to the provider's terms: the person always confirms.
    pub terms_on_install: bool,
    /// True when Tamma can download, checksum-verify, and install the official CLI directly
    /// without invoking PowerShell or shell scripts (Antigravity `agy` and Codex `codex`).
    pub direct_supported: bool,
}

impl InstallPlan {
    /// The plan for `recipe`: `launch` is [`Recipe::launch`]'s answer and `node`
    /// [`Recipe::node_shortfall`]'s.
    pub fn new(
        recipe: &Recipe,
        launch: Result<InstallLaunch, CantLaunch>,
        elevated: bool,
        node: Option<NodeShortfall>,
    ) -> Self {
        let (argv, missing) = match launch {
            Ok(l) => (l.argv, node.as_ref().map(|_| Missing::NodeTooOld)),
            Err(e) => (Vec::new(), Some(e.missing())),
        };
        let node = node.filter(|_| missing == Some(Missing::NodeTooOld));
        let direct_supported = DriverKind::parse(recipe.driver)
            .ok()
            .is_some_and(|d| crate::direct_install::is_supported(&d));
        InstallPlan {
            driver: recipe.driver.to_owned(),
            platform: recipe.platform,
            command: recipe.documented.to_owned(),
            argv,
            docs_url: recipe.docs,
            terms_url: recipe.terms,
            npm: matches!(recipe.method, Method::Npm(_)),
            missing,
            node,
            elevated,
            terms_on_install: recipe.terms_on_install,
            direct_supported,
        }
    }
}

/// A plain refusal for a driver without a reviewed install command here.
pub fn no_recipe() -> HubError {
    HubError::not_found(
        "Tamma has no official install command for this provider on this computer. Use How to install.",
    )
}
