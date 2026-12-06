//! **Install** (action `provider.cli.install`): each provider's own official install command for
//! its command-line tool, per platform, from the reviewed table below. Never from the ACP
//! registry, the network, disk or a project.
//!
//! Tamma runs the command exactly as the provider documents it: the provider's install script
//! fetched from the provider's own site at that moment, or the provider's own npm package.
//! Nothing is bundled, mirrored, cached or changed. The command runs in a terminal the person
//! watches and can type into, so a licence, terms or question the installer or the tool shows is
//! theirs to answer: no flag that accepts terms or answers "yes" is ever passed, and nothing is
//! piped into the installer. A provider or platform without an official command that installs
//! without a restart, an interactive installer or administrator rights has no entry here; it
//! keeps only "How to install".
//!
//! Never elevated: no entry uses `sudo`, `runas` or an administrator prompt, and the daemon asks
//! the person first when Tamma itself runs as an administrator ([`running_elevated`]), because
//! the installer would then run as one too.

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
    /// `/bin/sh -c` runs the documented line (`curl -fsSL <url> | bash`).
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
}

const CLAUDE_DOCS: &str = "https://code.claude.com/docs/en/setup";
const CLAUDE_TERMS: &str = "https://code.claude.com/docs/en/legal-and-compliance";
const CODEX_DOCS: &str = "https://learn.chatgpt.com/docs/codex/cli";
const CODEX_TERMS: &str = "https://github.com/openai/codex/blob/main/LICENSE";
const GEMINI_DOCS: &str = "https://geminicli.com/docs/get-started/installation/";
const GEMINI_TERMS: &str = "https://geminicli.com/docs/resources/tos-privacy/";
const OPENCODE_DOCS: &str = "https://opencode.ai/docs/";
const OPENCODE_TERMS: &str = "https://opencode.ai/legal/terms-of-service";
const PI_DOCS: &str =
    "https://github.com/earendil-works/pi/blob/main/packages/coding-agent/README.md";
const PI_TERMS: &str = "https://pi.dev/terms";
const AGY_DOCS: &str = "https://antigravity.google/docs/install?tab=cli";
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
    // Codex: OpenAI's standalone installer. Its y/N questions show in the terminal.
    entry(
        "codex",
        Platform::Windows,
        Method::PowerShell {
            script: "irm https://chatgpt.com/codex/install.ps1 | iex",
            bypass: true,
        },
        r#"powershell -ExecutionPolicy ByPass -c "irm https://chatgpt.com/codex/install.ps1 | iex""#,
        CODEX_DOCS,
        CODEX_TERMS,
    ),
    entry(
        "codex",
        Platform::Macos,
        Method::Shell("curl -fsSL https://chatgpt.com/codex/install.sh | sh"),
        "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        CODEX_DOCS,
        CODEX_TERMS,
    ),
    entry(
        "codex",
        Platform::Linux,
        Method::Shell("curl -fsSL https://chatgpt.com/codex/install.sh | sh"),
        "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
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
    // Pi: its documented npm install. Its install scripts can install Node with sudo, and on
    // Windows accept winget agreements for the person, so they are not used.
    entry(
        "pi",
        Platform::Windows,
        Method::Npm(PI_NPM),
        "npm install -g --ignore-scripts @earendil-works/pi-coding-agent",
        PI_DOCS,
        PI_TERMS,
    ),
    entry(
        "pi",
        Platform::Macos,
        Method::Npm(PI_NPM),
        "npm install -g --ignore-scripts @earendil-works/pi-coding-agent",
        PI_DOCS,
        PI_TERMS,
    ),
    entry(
        "pi",
        Platform::Linux,
        Method::Npm(PI_NPM),
        "npm install -g --ignore-scripts @earendil-works/pi-coding-agent",
        PI_DOCS,
        PI_TERMS,
    ),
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

/// Why an install can't start yet: something it needs isn't on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Missing {
    /// `npm` (Node.js) isn't found.
    Npm,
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
    /// Builds what to start, from `env` (the person's own environment, with the tool PATH).
    /// Windows PowerShell and `cmd.exe` come from the Windows folder, never from `PATH`.
    pub fn launch(&self, env: &[(String, String)]) -> Result<InstallLaunch, Missing> {
        let windows = self.platform == Platform::Windows;
        let mut env = env.to_vec();
        let argv = match self.method {
            Method::PowerShell { script, bypass } => {
                let ps = windows_program(&env, r"System32\WindowsPowerShell\v1.0\powershell.exe");
                let mut argv = vec![ps, "-NoProfile".to_owned()];
                if bypass {
                    argv.extend(["-ExecutionPolicy".to_owned(), "ByPass".to_owned()]);
                }
                argv.extend(["-Command".to_owned(), script.to_owned()]);
                argv
            }
            Method::Shell(line) => vec!["/bin/sh".to_owned(), "-c".to_owned(), line.to_owned()],
            Method::Npm(args) => {
                let npm = crate::detect::resolve_executable_in_env("npm", &env, windows)
                    .ok_or(Missing::Npm)?;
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
}

/// Whether this process runs with administrator rights (root, or an elevated Windows token).
/// An installer Tamma starts would then run with them too, so the person is asked first.
pub fn running_elevated() -> bool {
    #[cfg(unix)]
    {
        nix::unistd::geteuid().is_root()
    }
    #[cfg(windows)]
    {
        // The High (or System) mandatory level is present only in an elevated token.
        let whoami = windows_program(
            &[(
                "SystemRoot".to_owned(),
                std::env::var("SystemRoot").unwrap_or_default(),
            )],
            r"System32\whoami.exe",
        );
        std::process::Command::new(whoami)
            .args(["/groups", "/fo", "csv", "/nh"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .is_ok_and(|out| {
                let text = String::from_utf8_lossy(&out.stdout);
                text.contains("S-1-16-12288") || text.contains("S-1-16-16384")
            })
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// The plan Settings shows before anything runs.
#[derive(Clone, Debug, Serialize)]
pub struct InstallPlan {
    pub driver: String,
    pub platform: Platform,
    /// The command as the provider documents it.
    pub command: String,
    /// Exactly what Tamma starts.
    pub argv: Vec<String>,
    pub docs_url: &'static str,
    pub terms_url: &'static str,
    /// Something the install needs first (then `argv` is empty).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<Missing>,
    /// Tamma runs as an administrator: the installer would too, so the person is asked.
    pub elevated: bool,
    /// Installing is agreeing to the provider's terms: the person always confirms.
    pub terms_on_install: bool,
}

impl InstallPlan {
    /// The plan for `recipe` in `env`.
    pub fn new(recipe: &Recipe, env: &[(String, String)], elevated: bool) -> Self {
        let (argv, missing) = match recipe.launch(env) {
            Ok(l) => (l.argv, None),
            Err(m) => (Vec::new(), Some(m)),
        };
        InstallPlan {
            driver: recipe.driver.to_owned(),
            platform: recipe.platform,
            command: recipe.documented.to_owned(),
            argv,
            docs_url: recipe.docs,
            terms_url: recipe.terms,
            missing,
            elevated,
            terms_on_install: recipe.terms_on_install,
        }
    }
}

/// A plain refusal for a driver without a reviewed install command here.
pub fn no_recipe() -> HubError {
    HubError::not_found(
        "Tamma has no official install command for this provider on this computer. Use How to install.",
    )
}
