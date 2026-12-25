//! The Install button's commands (`tamma_providers::cli_install`): for every provider and
//! platform, exactly the provider's documented command, started exactly so, with the person's
//! environment unchanged; no flag that accepts terms or answers yes; never elevated; and only the
//! provider's own hosts and npm packages.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use tamma_providers::cli_install::{
    elevated_unless_known_not, node_at_least, recipe, CantLaunch, InstallPlan, Method, Missing,
    NodeShortfall, Platform, Recipe, BASH, NPM_SHIM_VAR, RECIPES,
};
use tamma_providers::ids::DriverKind;

const PS: &str = r"C:\Win\System32\WindowsPowerShell\v1.0\powershell.exe";
const CMD: &str = r"C:\Win\System32\cmd.exe";

/// What each provider documents, written out independently of the table.
struct Expected {
    driver: &'static str,
    platform: Platform,
    documented: &'static str,
    /// The arguments after the program (PowerShell, `/bin/bash` or npm).
    args: &'static [&'static str],
    docs: &'static str,
    terms: &'static str,
    terms_on_install: bool,
}

const fn ps(
    driver: &'static str,
    documented: &'static str,
    args: &'static [&'static str],
    docs: &'static str,
    terms: &'static str,
) -> Expected {
    Expected {
        driver,
        platform: Platform::Windows,
        documented,
        args,
        docs,
        terms,
        terms_on_install: false,
    }
}

const fn sh(
    driver: &'static str,
    platform: Platform,
    documented: &'static str,
    docs: &'static str,
    terms: &'static str,
) -> Expected {
    Expected {
        driver,
        platform,
        documented,
        args: &[],
        docs,
        terms,
        terms_on_install: false,
    }
}

const fn npm(
    driver: &'static str,
    platform: Platform,
    documented: &'static str,
    args: &'static [&'static str],
    docs: &'static str,
    terms: &'static str,
) -> Expected {
    Expected {
        driver,
        platform,
        documented,
        args,
        docs,
        terms,
        terms_on_install: false,
    }
}

const CLAUDE: (&str, &str) = (
    "https://code.claude.com/docs/en/setup",
    "https://code.claude.com/docs/en/legal-and-compliance",
);
const CODEX: (&str, &str) = (
    "https://learn.chatgpt.com/docs/codex/cli",
    "https://github.com/openai/codex/blob/main/LICENSE",
);
/// Codex's Windows command is in its README, not on the docs page.
const CODEX_WINDOWS_DOCS: &str = "https://github.com/openai/codex/blob/main/README.md";
const GEMINI: (&str, &str) = (
    "https://geminicli.com/docs/get-started/installation/",
    "https://geminicli.com/docs/resources/tos-privacy/",
);
const OPENCODE: (&str, &str) = (
    "https://opencode.ai/docs/",
    "https://opencode.ai/legal/terms-of-service",
);
const PI: (&str, &str) = (
    "https://github.com/earendil-works/pi/blob/main/packages/coding-agent/README.md",
    "https://pi.dev/terms",
);
const AGY: (&str, &str) = (
    "https://antigravity.google/download",
    "https://antigravity.google/terms/",
);
const KIMI: (&str, &str) = (
    "https://github.com/MoonshotAI/kimi-code",
    "https://github.com/MoonshotAI/kimi-code/blob/main/LICENSE",
);

const GEMINI_NPM: &[&str] = &["install", "-g", "@google/gemini-cli"];
const PI_NPM: &[&str] = &[
    "install",
    "-g",
    "--ignore-scripts",
    "@earendil-works/pi-coding-agent",
];

fn expected() -> Vec<Expected> {
    use Platform::{Linux, Macos};
    let agy = |mut e: Expected| {
        e.terms_on_install = true;
        e
    };
    vec![
        ps(
            "claudeAgent",
            "irm https://claude.ai/install.ps1 | iex",
            &["-Command", "irm https://claude.ai/install.ps1 | iex"],
            CLAUDE.0,
            CLAUDE.1,
        ),
        sh(
            "claudeAgent",
            Macos,
            "curl -fsSL https://claude.ai/install.sh | bash",
            CLAUDE.0,
            CLAUDE.1,
        ),
        sh(
            "claudeAgent",
            Linux,
            "curl -fsSL https://claude.ai/install.sh | bash",
            CLAUDE.0,
            CLAUDE.1,
        ),
        ps(
            "codex",
            r#"powershell -ExecutionPolicy ByPass -c "& ([scriptblock]::Create((irm https://chatgpt.com/codex/install.ps1))) -Release 0.180.0""#,
            &[
                "-ExecutionPolicy",
                "ByPass",
                "-Command",
                "& ([scriptblock]::Create((irm https://chatgpt.com/codex/install.ps1))) -Release 0.180.0",
            ],
            CODEX_WINDOWS_DOCS,
            CODEX.1,
        ),
        sh(
            "codex",
            Macos,
            "curl -fsSL https://chatgpt.com/codex/install.sh | sh -s -- --release 0.180.0",
            CODEX.0,
            CODEX.1,
        ),
        sh(
            "codex",
            Linux,
            "curl -fsSL https://chatgpt.com/codex/install.sh | sh -s -- --release 0.180.0",
            CODEX.0,
            CODEX.1,
        ),
        npm(
            "gemini",
            Platform::Windows,
            "npm install -g @google/gemini-cli",
            GEMINI_NPM,
            GEMINI.0,
            GEMINI.1,
        ),
        npm(
            "gemini",
            Macos,
            "npm install -g @google/gemini-cli",
            GEMINI_NPM,
            GEMINI.0,
            GEMINI.1,
        ),
        npm(
            "gemini",
            Linux,
            "npm install -g @google/gemini-cli",
            GEMINI_NPM,
            GEMINI.0,
            GEMINI.1,
        ),
        sh(
            "opencode",
            Macos,
            "curl -fsSL https://opencode.ai/v2/install | bash",
            OPENCODE.0,
            OPENCODE.1,
        ),
        sh(
            "opencode",
            Linux,
            "curl -fsSL https://opencode.ai/v2/install | bash",
            OPENCODE.0,
            OPENCODE.1,
        ),
        npm(
            "pi",
            Platform::Windows,
            "npm install -g --ignore-scripts @earendil-works/pi-coding-agent",
            PI_NPM,
            PI.0,
            PI.1,
        ),
        npm(
            "pi",
            Macos,
            "npm install -g --ignore-scripts @earendil-works/pi-coding-agent",
            PI_NPM,
            PI.0,
            PI.1,
        ),
        npm(
            "pi",
            Linux,
            "npm install -g --ignore-scripts @earendil-works/pi-coding-agent",
            PI_NPM,
            PI.0,
            PI.1,
        ),
        agy(ps(
            "antigravity",
            "irm https://antigravity.google/cli/install.ps1 | iex",
            &[
                "-Command",
                "irm https://antigravity.google/cli/install.ps1 | iex",
            ],
            AGY.0,
            AGY.1,
        )),
        agy(sh(
            "antigravity",
            Macos,
            "curl -fsSL https://antigravity.google/cli/install.sh | bash",
            AGY.0,
            AGY.1,
        )),
        agy(sh(
            "antigravity",
            Linux,
            "curl -fsSL https://antigravity.google/cli/install.sh | bash",
            AGY.0,
            AGY.1,
        )),
        ps(
            "acpRegistry:kimi-code",
            "irm https://code.kimi.com/kimi-code/install.ps1 | iex",
            &[
                "-Command",
                "irm https://code.kimi.com/kimi-code/install.ps1 | iex",
            ],
            KIMI.0,
            KIMI.1,
        ),
        sh(
            "acpRegistry:kimi-code",
            Macos,
            "curl -fsSL https://code.kimi.com/kimi-code/install.sh | bash",
            KIMI.0,
            KIMI.1,
        ),
        sh(
            "acpRegistry:kimi-code",
            Linux,
            "curl -fsSL https://code.kimi.com/kimi-code/install.sh | bash",
            KIMI.0,
            KIMI.1,
        ),
    ]
}

/// Writes an executable stand-in program `name` in `dir`.
fn program(dir: &Path, name: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    p
}

/// A folder holding a fake `npm` (and `npm.cmd`) for the npm entries, and a stand-in `bash`
/// (so the table's checks don't depend on the computer running them having `/bin/bash`).
fn npm_folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in ["npm", "npm.cmd", "bash"] {
        program(dir.path(), name);
    }
    dir
}

fn env_for(platform: Platform, bin: &Path) -> Vec<(String, String)> {
    let mut env = vec![
        ("PATH".to_owned(), bin.display().to_string()),
        ("HOME".to_owned(), bin.display().to_string()),
        ("LANG".to_owned(), "en_US.UTF-8".to_owned()),
    ];
    if platform == Platform::Windows {
        env.push(("SystemRoot".to_owned(), r"C:\Win".to_owned()));
        env.push(("PATHEXT".to_owned(), ".COM;.EXE;.BAT;.CMD".to_owned()));
    }
    env
}

/// Whether this computer's folders can be put in `platform`'s `PATH`. macOS and Linux split
/// `PATH` at `:`, so a Windows folder (`C:\\…`) can't be one of its entries: there, the rows
/// that look `npm` up as macOS or Linux would run on those systems are checked on them only.
fn host_can_spell(platform: Platform) -> bool {
    !cfg!(windows) || platform == Platform::Windows
}

fn driver(r: &Recipe) -> DriverKind {
    DriverKind::parse(r.driver).unwrap()
}

#[test]
fn every_provider_and_platform_runs_exactly_its_documented_command() {
    let want = expected();
    assert_eq!(RECIPES.len(), want.len(), "an entry was added or removed");
    let bin = npm_folder();
    for e in &want {
        let r = recipe(&DriverKind::parse(e.driver).unwrap(), e.platform)
            .unwrap_or_else(|| panic!("{} on {:?}", e.driver, e.platform));
        let what = format!("{} on {:?}", e.driver, e.platform);
        assert_eq!(r.documented, e.documented, "{what}");
        assert_eq!((r.docs, r.terms), (e.docs, e.terms), "{what}");
        assert_eq!(r.terms_on_install, e.terms_on_install, "{what}");

        if !host_can_spell(e.platform) {
            continue;
        }
        let env = env_for(e.platform, bin.path());
        let bash = bin.path().join("bash");
        let launch = r.launch_with(&env, &bash).unwrap();
        let argv: Vec<&str> = launch.argv.iter().map(String::as_str).collect();
        match r.method {
            Method::PowerShell { .. } => {
                assert_eq!(argv[0], PS, "{what}");
                assert_eq!(&argv[1..], e.args, "{what}");
                assert_eq!(
                    launch.env, env,
                    "{what}: the environment is the person's own"
                );
            }
            Method::Shell(line) => {
                // A failed download fails the install: the pipeline's status is curl's too.
                let piped = format!("set -o pipefail; {}", e.documented);
                let bash = bash.display().to_string();
                assert_eq!(argv, [bash.as_str(), "-c", piped.as_str()], "{what}");
                assert_eq!(line, e.documented, "{what}");
                assert_eq!(
                    launch.env, env,
                    "{what}: the environment is the person's own"
                );
            }
            Method::Npm(_) if e.platform == Platform::Windows => {
                // npm.cmd runs through cmd.exe, its quoted path in a variable (as sign-in does).
                assert_eq!(
                    &argv[..5],
                    [CMD, "/D", "/V:OFF", "/C", "@%TAMMA_INSTALL_SHIM%"],
                    "{what}"
                );
                assert_eq!(&argv[5..], e.args, "{what}");
                let npm_cmd = bin.path().join("npm.cmd");
                let mut want_env = env.clone();
                want_env.push((
                    NPM_SHIM_VAR.to_owned(),
                    format!("\"{}\"", npm_cmd.display()),
                ));
                assert_eq!(launch.env, want_env, "{what}");
            }
            Method::Npm(_) => {
                assert_eq!(
                    argv[0],
                    bin.path().join("npm").display().to_string(),
                    "{what}"
                );
                assert_eq!(&argv[1..], e.args, "{what}");
                assert_eq!(
                    launch.env, env,
                    "{what}: the environment is the person's own"
                );
            }
        }
        // The documented line and what starts are the same command.
        let started = argv[1..].join(" ");
        if let Method::Npm(args) = r.method {
            assert_eq!(format!("npm {}", args.join(" ")), e.documented, "{what}");
        } else {
            let script = argv.last().unwrap();
            let script = script.strip_prefix("set -o pipefail; ").unwrap_or(script);
            assert!(e.documented.contains(script), "{what}: {started}");
        }
    }
}

#[test]
fn no_command_accepts_terms_answers_yes_or_elevates() {
    let bin = npm_folder();
    for r in RECIPES.iter().filter(|r| host_can_spell(r.platform)) {
        let launch = r
            .launch_with(&env_for(r.platform, bin.path()), &bin.path().join("bash"))
            .unwrap();
        let mut words: Vec<String> = launch.argv.clone();
        words.extend(r.documented.split_whitespace().map(str::to_owned));
        for w in &words {
            let w = w.to_ascii_lowercase();
            for bad in [
                "accept",
                "agree",
                "--yes",
                "-y",
                "/y",
                "yes",
                "--force",
                "-f",
                "/quiet",
                "/passive",
                "/s",
                "--silent",
                "--non-interactive",
                "--noninteractive",
                "-noninteractive",
                "sudo",
                "doas",
                "pkexec",
                "runas",
                "-verb",
                "start-process",
                "su",
            ] {
                assert_ne!(w, bad, "{} on {:?}: {w}", r.driver, r.platform);
            }
            assert!(
                !w.contains("accept"),
                "{} on {:?}: {w}",
                r.driver,
                r.platform
            );
            assert!(
                !w.contains("license"),
                "{} on {:?}: {w}",
                r.driver,
                r.platform
            );
        }
        // Nothing is piped into the installer, and no variable answers for the person.
        for line in launch.argv.iter().filter(|a| a.contains('|')) {
            assert!(!line.to_ascii_lowercase().starts_with("yes"), "{line}");
            assert!(!line.contains("echo"), "{line}");
        }
        for (k, _) in &launch.env {
            let k = k.to_ascii_lowercase();
            assert!(
                !(k.contains("accept")
                    || k.contains("noninteractive")
                    || k.contains("non_interactive")
                    || k == "ci"),
                "{} on {:?}: {k}",
                r.driver,
                r.platform
            );
        }
    }
}

/// Each provider's own hosts and npm packages, from its install page.
fn owned(driver: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match driver {
        "claudeAgent" => (&["claude.ai"], &[]),
        "codex" => (&["chatgpt.com"], &[]),
        "gemini" => (&[], &["@google/gemini-cli"]),
        "opencode" => (&["opencode.ai"], &[]),
        "pi" => (&[], &["@earendil-works/pi-coding-agent"]),
        "antigravity" => (&["antigravity.google"], &[]),
        "acpRegistry:kimi-code" => (&["code.kimi.com"], &[]),
        other => panic!("no owner list for {other}"),
    }
}

#[test]
fn commands_reach_only_the_providers_own_hosts_and_packages() {
    for r in RECIPES {
        let (hosts, packages) = owned(r.driver);
        let urls: Vec<&str> = r
            .documented
            .split(|c: char| c.is_whitespace() || c == '"')
            .filter(|w| w.contains("://"))
            .collect();
        for url in &urls {
            let u = reqwest::Url::parse(url).unwrap();
            assert_eq!(u.scheme(), "https", "{url}");
            assert!(
                hosts.contains(&u.host_str().unwrap()),
                "{} on {:?} fetches from {url}",
                r.driver,
                r.platform
            );
        }
        match r.method {
            Method::Npm(args) => {
                assert!(urls.is_empty());
                let pkgs: Vec<&&str> = args
                    .iter()
                    .filter(|a| !a.starts_with('-') && **a != "install")
                    .collect();
                assert_eq!(pkgs.len(), 1, "{args:?}");
                assert!(
                    packages.contains(pkgs[0]),
                    "{} installs {}",
                    r.driver,
                    pkgs[0]
                );
            }
            Method::PowerShell { script, .. } | Method::Shell(script) => {
                assert_eq!(urls.len(), 1, "{}", r.documented);
                assert!(script.contains(urls[0]));
            }
        }
    }
}

#[test]
fn providers_without_an_official_scriptable_install_have_no_button() {
    use Platform::{Linux, Macos, Windows};
    for p in [Windows, Macos, Linux] {
        // Cursor's install page installs a different product now.
        assert!(recipe(&DriverKind::Cursor, p).is_none());
        // Registry agents other than Kimi Code aren't reviewed.
        for id in [
            "acpRegistry:qwen-code",
            "acpRegistry:kimi",
            "acpRegistry:goose",
        ] {
            assert!(recipe(&DriverKind::parse(id).unwrap(), p).is_none(), "{id}");
        }
    }
    // OpenCode documents no Windows command.
    assert!(recipe(&DriverKind::OpenCode, Windows).is_none());
    assert!(recipe(&DriverKind::OpenCode, Macos).is_some());
    // Every built-in provider but Cursor has one on each platform it documents.
    for d in [
        DriverKind::ClaudeAgent,
        DriverKind::Codex,
        DriverKind::Gemini,
        DriverKind::Pi,
        DriverKind::Antigravity,
    ] {
        for p in [Windows, Macos, Linux] {
            assert!(recipe(&d, p).is_some(), "{d} on {p:?}");
        }
    }
}

#[test]
fn npm_installs_need_node_first() {
    let empty = tempfile::tempdir().unwrap();
    // Windows resolution reads only this environment, so nothing on the test computer leaks in.
    let r = recipe(&DriverKind::Gemini, Platform::Windows).unwrap();
    let env = env_for(Platform::Windows, empty.path());
    assert_eq!(r.launch(&env), Err(CantLaunch::NpmNotFound));
    let plan = InstallPlan::new(r, r.launch(&env), false, None);
    assert_eq!(plan.missing, Some(Missing::Npm));
    assert!(plan.argv.is_empty());
    assert_eq!(plan.command, "npm install -g @google/gemini-cli");
}

#[test]
fn the_plan_shows_the_documented_command_what_starts_and_the_terms() {
    let bin = npm_folder();
    let r = recipe(&DriverKind::Antigravity, Platform::Windows).unwrap();
    let env = env_for(Platform::Windows, bin.path());
    let plan = InstallPlan::new(r, r.launch(&env), true, None);
    let v = serde_json::to_value(&plan).unwrap();
    assert_eq!(v["driver"], "antigravity");
    assert_eq!(v["platform"], "windows");
    assert_eq!(
        v["command"],
        "irm https://antigravity.google/cli/install.ps1 | iex"
    );
    assert_eq!(v["argv"][0], PS);
    assert_eq!(v["docs_url"], "https://antigravity.google/download");
    assert_eq!(v["terms_url"], "https://antigravity.google/terms/");
    assert_eq!(v["npm"], false);
    assert_eq!(v["terms_on_install"], true);
    assert_eq!(v["elevated"], true);
    assert!(v.get("missing").is_none());
    for r in RECIPES {
        assert_eq!(driver(r).wire(), r.driver);
    }
}

#[test]
fn not_knowing_whether_tamma_is_an_administrator_counts_as_being_one() {
    assert!(elevated_unless_known_not(Err(std::io::Error::other(
        "the token couldn't be read"
    ))));
    assert!(elevated_unless_known_not(Ok(true)));
    assert!(!elevated_unless_known_not(Ok(false)));
}

#[test]
fn node_versions_compare_by_major_then_minor() {
    assert!(node_at_least("v22.19.0", (22, 19)));
    assert!(node_at_least("22.20.1\n", (22, 19)));
    assert!(node_at_least("v24.0.0", (22, 19)));
    assert!(!node_at_least("v22.18.9", (22, 19)));
    assert!(!node_at_least("v20.11.1", (22, 19)));
    assert!(!node_at_least("not a version", (22, 19)));
    assert!(!node_at_least("v22", (22, 19)));
}

#[test]
fn pi_needs_node_22_19_and_says_what_it_found() {
    if host_can_spell(Platform::Linux) {
        pi_on_linux_needs_node_22_19();
    }
    // Without npm, that is what is missing, and Node isn't read. On macOS and Linux npm is also
    // looked for in fixed folders (`/usr/local/bin`, Homebrew) that an empty `PATH` can't hide;
    // Windows resolution reads only this environment, so nothing on the test computer leaks in.
    let empty = tempfile::tempdir().unwrap();
    let none = env_for(Platform::Windows, empty.path());
    let pi_windows = recipe(&DriverKind::Pi, Platform::Windows).unwrap();
    assert_eq!(
        pi_windows.node_shortfall(&none, |_| panic!("not read")),
        None
    );
    let plan = InstallPlan::new(pi_windows, pi_windows.launch(&none), false, None);
    assert_eq!(plan.missing, Some(Missing::Npm));
}

fn pi_on_linux_needs_node_22_19() {
    let bin = npm_folder();
    program(bin.path(), "node");
    let env = env_for(Platform::Linux, bin.path());
    let pi = recipe(&DriverKind::Pi, Platform::Linux).unwrap();
    let short = pi
        .node_shortfall(&env, |_| Some("v20.11.1".to_owned()))
        .unwrap();
    assert_eq!(
        short,
        NodeShortfall {
            required: "22.19".to_owned(),
            found: Some("v20.11.1".to_owned()),
        }
    );
    assert!(short.message().contains("22.19"), "{}", short.message());
    assert!(short.message().contains("v20.11.1"), "{}", short.message());

    // The plan says so, still shows what would start, and names the npm install.
    let plan = InstallPlan::new(pi, pi.launch(&env), false, Some(short));
    let v = serde_json::to_value(&plan).unwrap();
    assert_eq!(v["missing"], "node_too_old");
    assert_eq!(v["node"]["required"], "22.19");
    assert_eq!(v["node"]["found"], "v20.11.1");
    assert_eq!(v["npm"], true);
    assert!(!plan.argv.is_empty());

    // New enough: nothing is missing.
    assert_eq!(
        pi.node_shortfall(&env, |_| Some("v22.19.0".to_owned())),
        None
    );
    // A version that can't be read is a shortfall, not a pass.
    let unread = pi.node_shortfall(&env, |_| None).unwrap();
    assert_eq!(unread.found, None);
    assert!(unread.message().contains("couldn't read"));
    // Gemini names no minimum, so its Node isn't checked.
    let gemini = recipe(&DriverKind::Gemini, Platform::Linux).unwrap();
    assert_eq!(gemini.node_shortfall(&env, |_| panic!("not read")), None);
}

/// `PATH` with `first` before `second`, in the platform's separator.
fn path_of(platform: Platform, first: &Path, second: &Path) -> String {
    let sep = if platform == Platform::Windows {
        ";"
    } else {
        ":"
    };
    format!("{}{sep}{}", first.display(), second.display())
}

/// Which `node` the check reads, for `pi` on `platform` with `env`.
fn node_read(platform: Platform, env: &[(String, String)]) -> Option<std::path::PathBuf> {
    let pi = recipe(&DriverKind::Pi, platform).unwrap();
    let mut asked = None;
    pi.node_shortfall(env, |node| {
        asked = Some(node.to_path_buf());
        Some("v22.19.0".to_owned())
    });
    asked
}

#[test]
fn on_macos_and_linux_the_node_checked_is_the_first_on_path_as_npm_runs_it() {
    // `npm` starts with `#!/usr/bin/env node`: a `node` beside it doesn't win over PATH's.
    let first = tempfile::tempdir().unwrap();
    let npm_dir = npm_folder();
    let on_path = program(first.path(), "node");
    program(npm_dir.path(), "node");
    for platform in [Platform::Macos, Platform::Linux]
        .into_iter()
        .filter(|p| host_can_spell(*p))
    {
        let mut env = env_for(platform, npm_dir.path());
        env[0].1 = path_of(platform, first.path(), npm_dir.path());
        assert_eq!(
            node_read(platform, &env),
            Some(on_path.clone()),
            "{platform:?}"
        );
    }
}

#[test]
fn on_windows_the_node_checked_is_the_one_beside_npm_cmd_when_there_is_one() {
    // `npm.cmd` runs `%~dp0\node.exe` when it exists, whatever PATH says; else PATH's node.
    let first = tempfile::tempdir().unwrap();
    let npm_dir = npm_folder();
    let on_path = program(first.path(), "node.exe");
    let mut env = env_for(Platform::Windows, npm_dir.path());
    env[0].1 = path_of(Platform::Windows, first.path(), npm_dir.path());
    assert_eq!(node_read(Platform::Windows, &env), Some(on_path));
    let beside = program(npm_dir.path(), "node.exe");
    assert_eq!(node_read(Platform::Windows, &env), Some(beside));
}

#[test]
fn without_bash_a_curl_bash_line_is_unavailable_and_says_why() {
    let bin = npm_folder();
    let gone = bin.path().join("no-such-bash");
    for (driver, platform) in [
        (DriverKind::ClaudeAgent, Platform::Linux),
        (DriverKind::Codex, Platform::Macos),
    ] {
        let r = recipe(&driver, platform).unwrap();
        let env = env_for(platform, bin.path());
        let launch = r.launch_with(&env, &gone);
        assert_eq!(launch, Err(CantLaunch::BashNotFound), "{driver}");
        let v = serde_json::to_value(InstallPlan::new(r, launch, false, None)).unwrap();
        assert_eq!(v["missing"], "bash", "{driver}");
        assert_eq!(v["argv"], serde_json::json!([]), "{driver}");
        assert!(CantLaunch::BashNotFound.message().contains("/bin/bash"));
    }
    // Only the curl | bash lines need it: npm installs are unaffected.
    let gemini = recipe(&DriverKind::Gemini, Platform::Linux).unwrap();
    if host_can_spell(Platform::Linux) {
        assert!(gemini
            .launch_with(&env_for(Platform::Linux, bin.path()), &gone)
            .is_ok());
    }
    // On this computer the shell is /bin/bash itself.
    assert_eq!(BASH, "/bin/bash");
}
