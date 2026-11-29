//! D11-4 (`TAM-83`): typed Xcode automation.
//!
//! * A structured planner turns `(project_or_workspace, scheme, destination, build_log)` plus
//!   a typed command into an argv for `xcodebuild`, `xcrun simctl` or SwiftPM — never a shell
//!   string — and refuses option injection.
//! * Signing changes (signing build settings or provisioning flags) and credential dialogs
//!   **always** escalate to the person; the planner never auto-approves them, regardless of
//!   the Autonomy Dial.
//! * A diagnostics parser normalizes compiler / test output into a structured report and
//!   detects credential prompts.
//! * Xcode MCP capability discovery is filtered by workspace governance.
//! * Commands run through [`crate::exec`], which scrubs every input-authority variable: a
//!   terminal or script entry point never inherits OS input authority.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit::{AuditEvent, Auditor};
use crate::error::{codes, CuError, ErrorKind, Result};
use crate::exec::{CommandRunner, Invocation};
use crate::redact::scrub_text;

/// Build settings that change code signing.
pub const SIGNING_SETTINGS: &[&str] = &[
    "CODE_SIGN_IDENTITY",
    "CODE_SIGN_STYLE",
    "CODE_SIGN_ENTITLEMENTS",
    "CODE_SIGNING_ALLOWED",
    "CODE_SIGNING_REQUIRED",
    "DEVELOPMENT_TEAM",
    "PROVISIONING_PROFILE",
    "PROVISIONING_PROFILE_SPECIFIER",
    "OTHER_CODE_SIGN_FLAGS",
    "EXPANDED_CODE_SIGN_IDENTITY",
];

/// Name fragments that mark a build setting as signing-related even when it is not listed in
/// [`SIGNING_SETTINGS`] (new Xcode releases add keys; matching is deliberately broad).
const SIGNING_FRAGMENTS: &[&str] = &["SIGN", "PROVISION", "ENTITLEMENT", "KEYCHAIN", "TEAM"];

/// Benign build settings an agent may override. Anything else that is not signing-related
/// (tool paths such as `CC` / `LD` / `SWIFT_EXEC`, linker or script flags, output locations)
/// is refused outright.
pub const ALLOWED_SETTINGS: &[&str] = &[
    "ONLY_ACTIVE_ARCH",
    "ARCHS",
    "EXCLUDED_ARCHS",
    "SDKROOT",
    "SWIFT_VERSION",
    "SWIFT_ACTIVE_COMPILATION_CONDITIONS",
    "SWIFT_OPTIMIZATION_LEVEL",
    "SWIFT_TREAT_WARNINGS_AS_ERRORS",
    "SWIFT_STRICT_CONCURRENCY",
    "GCC_OPTIMIZATION_LEVEL",
    "GCC_PREPROCESSOR_DEFINITIONS",
    "GCC_TREAT_WARNINGS_AS_ERRORS",
    "ENABLE_TESTABILITY",
    "DEBUG_INFORMATION_FORMAT",
    "COMPILER_INDEX_STORE_ENABLE",
    "IPHONEOS_DEPLOYMENT_TARGET",
    "MACOSX_DEPLOYMENT_TARGET",
    "TVOS_DEPLOYMENT_TARGET",
    "WATCHOS_DEPLOYMENT_TARGET",
    "XROS_DEPLOYMENT_TARGET",
    "TARGETED_DEVICE_FAMILY",
    "CLANG_ENABLE_CODE_COVERAGE",
    "ENABLE_USER_SCRIPT_SANDBOXING",
];

/// Whether a build setting touches code signing, provisioning, entitlements or keychains.
pub fn is_signing_setting(name: &str) -> bool {
    SIGNING_SETTINGS.contains(&name) || SIGNING_FRAGMENTS.iter().any(|f| name.contains(f))
}

/// `xcodebuild` flags that may mutate signing assets.
pub const SIGNING_FLAGS: &[&str] = &[
    "-allowProvisioningUpdates",
    "-allowProvisioningDeviceRegistration",
];

/// Where the build runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Destination {
    Simulator { name: String, os: Option<String> },
    SimulatorId { udid: String },
    Macos,
    GenericIos,
}

impl Destination {
    fn spec(&self) -> String {
        match self {
            Destination::Simulator { name, os } => match os {
                Some(os) => format!("platform=iOS Simulator,name={name},OS={os}"),
                None => format!("platform=iOS Simulator,name={name}"),
            },
            Destination::SimulatorId { udid } => format!("platform=iOS Simulator,id={udid}"),
            Destination::Macos => "platform=macOS".to_owned(),
            Destination::GenericIos => "generic/platform=iOS".to_owned(),
        }
    }
}

/// The bound Xcode target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XcodeTarget {
    #[serde(default)]
    pub workspace: Option<PathBuf>,
    #[serde(default)]
    pub project: Option<PathBuf>,
    pub scheme: String,
    pub destination: Destination,
    /// Optional build-log label (`[A-Za-z0-9_-]{1,64}`). Logs are always written inside the
    /// daemon-owned log directory; callers never choose a path.
    #[serde(default)]
    pub build_log: Option<String>,
}

/// A typed command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum XcodeCommand {
    Build {
        #[serde(default)]
        configuration: Option<String>,
    },
    Test {
        #[serde(default)]
        only_testing: Vec<String>,
    },
    Clean,
    SimBoot {
        udid: String,
    },
    SimInstall {
        udid: String,
        app_path: PathBuf,
    },
    SimLaunch {
        udid: String,
        bundle_id: String,
    },
    SimOpenUrl {
        udid: String,
        url: String,
    },
    SwiftBuild {
        package_path: PathBuf,
        #[serde(default)]
        configuration: Option<String>,
    },
    SwiftTest {
        package_path: PathBuf,
        #[serde(default)]
        filter: Option<String>,
    },
}

/// Why a request needs the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Escalation {
    Signing { settings: Vec<String> },
    Credential { prompt: String },
}

/// The binding recorded with every command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Binding {
    pub project_or_workspace: Option<String>,
    pub scheme: Option<String>,
    pub destination: Option<String>,
    pub build_log: Option<String>,
}

/// A planned invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandPlan {
    pub invocation: Invocation,
    pub binding: Binding,
    pub mutating: bool,
    /// Present when the plan must go to the person instead of running.
    pub escalation: Option<Escalation>,
}

fn safe_token(s: &str, what: &str) -> Result<()> {
    if s.is_empty()
        || s.len() > 256
        || s.starts_with('-')
        || s.chars().any(|c| c.is_control() || c == '\0')
    {
        return Err(CuError::invalid(format!(
            "{what} must be 1-256 printable characters and must not start with '-'"
        )));
    }
    Ok(())
}

fn safe_path(p: &Path, what: &str, ext: Option<&str>) -> Result<String> {
    let s = p.to_string_lossy().into_owned();
    safe_token(&s, what)?;
    if p.components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(CuError::forbidden(
            codes::PATH_ESCAPE,
            format!("{what} must not contain `..`"),
        ));
    }
    if let Some(ext) = ext {
        if p.extension().and_then(|e| e.to_str()) != Some(ext) {
            return Err(CuError::invalid(format!("{what} must end in .{ext}")));
        }
    }
    Ok(s)
}

fn log_label(label: &str) -> Result<String> {
    if label.is_empty()
        || label.len() > 64
        || !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(CuError::forbidden(
            codes::PATH_ESCAPE,
            "build_log is a label ([A-Za-z0-9_-]{1,64}), not a path",
        ));
    }
    Ok(label.to_owned())
}

/// Writes a build log inside `root` (created `0700`) as a new `0600` file. `create_new`
/// never follows or reuses an existing entry, so a planted symlink cannot redirect it.
fn write_log(root: &Path, name: &str, text: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::symlink_metadata(root)?.file_type().is_symlink() {
            return Err(CuError::forbidden(
                codes::PATH_ESCAPE,
                "the log directory is a symlink",
            ));
        }
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = root.join(name);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&path)?;
    std::io::Write::write_all(&mut f, text.as_bytes())?;
    Ok(path)
}

fn udid(u: &str) -> Result<()> {
    if u == "booted"
        || (!u.is_empty() && u.len() <= 64 && u.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
    {
        Ok(())
    } else {
        Err(CuError::invalid(
            "udid must be a simulator UDID or `booted`",
        ))
    }
}

/// Plans a command. `settings` are `KEY=VALUE` build-setting overrides; `flags` are extra
/// `xcodebuild` flags (only signing flags are recognized, and they escalate).
pub fn plan(
    target: Option<&XcodeTarget>,
    cmd: &XcodeCommand,
    settings: &[(String, String)],
    flags: &[String],
) -> Result<CommandPlan> {
    let mut signing: Vec<String> = Vec::new();
    for f in flags {
        if SIGNING_FLAGS.contains(&f.as_str()) {
            signing.push(f.clone());
        } else {
            return Err(CuError::invalid(
                "only recognized xcodebuild flags are accepted",
            ));
        }
    }
    for (k, v) in settings {
        if k.is_empty()
            || !k
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(CuError::invalid("build setting names are UPPER_SNAKE_CASE"));
        }
        if v.chars().any(char::is_control) {
            return Err(CuError::invalid("build setting values must be printable"));
        }
        if is_signing_setting(k) {
            signing.push(k.clone());
        } else if !ALLOWED_SETTINGS.contains(&k.as_str()) {
            return Err(CuError::forbidden(
                codes::POLICY_REFUSED,
                format!("build setting `{k}` is not on the override allowlist"),
            ));
        }
    }
    let empty_binding = Binding {
        project_or_workspace: None,
        scheme: None,
        destination: None,
        build_log: None,
    };
    let (invocation, binding, mutating) = match cmd {
        XcodeCommand::Build { .. } | XcodeCommand::Test { .. } | XcodeCommand::Clean => {
            let t = target.ok_or_else(|| CuError::invalid("xcodebuild commands need a target"))?;
            let (flag, container) = match (&t.workspace, &t.project) {
                (Some(w), None) => (
                    "-workspace",
                    safe_path(w, "workspace", Some("xcworkspace"))?,
                ),
                (None, Some(p)) => ("-project", safe_path(p, "project", Some("xcodeproj"))?),
                _ => {
                    return Err(CuError::invalid(
                        "pass exactly one of `workspace` or `project`",
                    ))
                }
            };
            safe_token(&t.scheme, "scheme")?;
            let dest = t.destination.spec();
            let mut args = vec![
                flag.to_owned(),
                container.clone(),
                "-scheme".into(),
                t.scheme.clone(),
                "-destination".into(),
                dest.clone(),
            ];
            match cmd {
                XcodeCommand::Build { configuration } => {
                    if let Some(c) = configuration {
                        safe_token(c, "configuration")?;
                        args.extend(["-configuration".into(), c.clone()]);
                    }
                    args.push("build".into());
                }
                XcodeCommand::Test { only_testing } => {
                    args.push("test".into());
                    for t in only_testing {
                        safe_token(t, "test identifier")?;
                        args.push(format!("-only-testing:{t}"));
                    }
                }
                _ => args.push("clean".into()),
            }
            args.extend(flags.iter().cloned());
            args.extend(settings.iter().map(|(k, v)| format!("{k}={v}")));
            let log = t.build_log.as_deref().map(log_label).transpose()?;
            (
                Invocation::new("xcodebuild", args),
                Binding {
                    project_or_workspace: Some(container),
                    scheme: Some(t.scheme.clone()),
                    destination: Some(dest),
                    build_log: log,
                },
                matches!(cmd, XcodeCommand::Clean),
            )
        }
        XcodeCommand::SimBoot { udid: u } => {
            udid(u)?;
            (
                Invocation::new("xcrun", ["simctl", "boot", u.as_str()]),
                empty_binding,
                true,
            )
        }
        XcodeCommand::SimInstall { udid: u, app_path } => {
            udid(u)?;
            let app = safe_path(app_path, "app_path", Some("app"))?;
            (
                Invocation::new(
                    "xcrun",
                    vec!["simctl".to_owned(), "install".into(), u.clone(), app],
                ),
                empty_binding,
                true,
            )
        }
        XcodeCommand::SimLaunch { udid: u, bundle_id } => {
            udid(u)?;
            if !bundle_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                || bundle_id.is_empty()
            {
                return Err(CuError::invalid("invalid bundle id"));
            }
            (
                Invocation::new(
                    "xcrun",
                    ["simctl", "launch", u.as_str(), bundle_id.as_str()],
                ),
                empty_binding,
                true,
            )
        }
        XcodeCommand::SimOpenUrl { udid: u, url } => {
            udid(u)?;
            crate::device::backend::validate_deep_link(url)?;
            (
                Invocation::new("xcrun", ["simctl", "openurl", u.as_str(), url.as_str()]),
                empty_binding,
                true,
            )
        }
        XcodeCommand::SwiftBuild {
            package_path,
            configuration,
        }
        | XcodeCommand::SwiftTest {
            package_path,
            filter: configuration,
        } => {
            let pkg = safe_path(package_path, "package_path", None)?;
            let is_test = matches!(cmd, XcodeCommand::SwiftTest { .. });
            let mut args = vec![
                if is_test { "test" } else { "build" }.to_owned(),
                "--package-path".into(),
                pkg.clone(),
            ];
            if let Some(c) = configuration {
                safe_token(c, if is_test { "filter" } else { "configuration" })?;
                if is_test {
                    args.extend(["--filter".into(), c.clone()]);
                } else {
                    args.extend(["-c".into(), c.clone()]);
                }
            }
            (
                Invocation::new("swift", args),
                Binding {
                    project_or_workspace: Some(pkg),
                    scheme: None,
                    destination: None,
                    build_log: None,
                },
                false,
            )
        }
    };
    let escalation = (!signing.is_empty()).then_some(Escalation::Signing { settings: signing });
    Ok(CommandPlan {
        invocation,
        binding,
        mutating,
        escalation,
    })
}

// ------------------------------------------------------------------------- diagnostics

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildStatus {
    Succeeded,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestCase {
    pub name: String,
    pub passed: bool,
}

/// Structured build / test report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuildReport {
    pub status: BuildStatus,
    pub errors: usize,
    pub warnings: usize,
    pub diagnostics: Vec<Diagnostic>,
    pub tests_passed: usize,
    pub tests_failed: usize,
    pub tests: Vec<TestCase>,
    pub escalations: Vec<Escalation>,
}

const CREDENTIAL_MARKERS: &[&str] = &[
    "errSecInternalComponent",
    "User interaction is not allowed",
    "wants to sign using key",
    "wants to use your confidential information",
    "Enter your password",
    "requires a development team",
    "No signing certificate",
    "No profiles for",
    "Signing for",
];

fn parse_location(line: &str) -> Option<Diagnostic> {
    for (marker, severity) in [
        (": error: ", Severity::Error),
        (": warning: ", Severity::Warning),
        (": note: ", Severity::Note),
    ] {
        if let Some(idx) = line.find(marker) {
            let loc = &line[..idx];
            let message = scrub_text(line[idx + marker.len()..].trim());
            let mut parts = loc.rsplitn(3, ':');
            let a = parts.next();
            let b = parts.next();
            let c = parts.next();
            let (file, l, col) = match (c, b, a) {
                (Some(f), Some(l), Some(col))
                    if l.parse::<u32>().is_ok() && col.parse::<u32>().is_ok() =>
                {
                    (Some(f.to_owned()), l.parse().ok(), col.parse().ok())
                }
                _ => match (b, a) {
                    (Some(f), Some(l)) if l.parse::<u32>().is_ok() => (
                        Some(format!(
                            "{}{f}",
                            c.map(|c| format!("{c}:")).unwrap_or_default()
                        )),
                        l.parse().ok(),
                        None,
                    ),
                    _ => (Some(loc.to_owned()), None, None),
                },
            };
            return Some(Diagnostic {
                severity,
                file,
                line: l,
                column: col,
                message,
            });
        }
    }
    for (prefix, severity) in [
        ("error: ", Severity::Error),
        ("warning: ", Severity::Warning),
        ("note: ", Severity::Note),
    ] {
        if let Some(rest) = line.trim_start().strip_prefix(prefix) {
            return Some(Diagnostic {
                severity,
                file: None,
                line: None,
                column: None,
                message: scrub_text(rest.trim()),
            });
        }
    }
    None
}

fn parse_test(line: &str) -> Option<TestCase> {
    // XCTest: Test Case '-[Mod.Class testX]' passed (0.003 seconds).
    if let Some(rest) = line.trim().strip_prefix("Test Case '") {
        let (name, tail) = rest.split_once('\'')?;
        if tail.contains(" passed") {
            return Some(TestCase {
                name: name.to_owned(),
                passed: true,
            });
        }
        if tail.contains(" failed") {
            return Some(TestCase {
                name: name.to_owned(),
                passed: false,
            });
        }
    }
    // swift-testing: ✔ Test example() passed after 0.001 seconds.
    let t = line.trim();
    for (mark, passed) in [("✔ Test ", true), ("✘ Test ", false)] {
        if let Some(rest) = t.strip_prefix(mark) {
            let name = rest
                .split(" passed")
                .next()?
                .split(" failed")
                .next()?
                .trim();
            return Some(TestCase {
                name: name.to_owned(),
                passed,
            });
        }
    }
    None
}

/// Parses `xcodebuild` / SwiftPM output.
pub fn parse_diagnostics(output: &str) -> BuildReport {
    let mut diagnostics = Vec::new();
    let mut tests = Vec::new();
    let mut status = BuildStatus::Unknown;
    let mut escalations = Vec::new();
    for line in output.lines() {
        let t = line.trim();
        if t.contains("** BUILD SUCCEEDED **")
            || t.contains("** TEST SUCCEEDED **")
            || t.starts_with("Build complete!")
        {
            if status != BuildStatus::Failed {
                status = BuildStatus::Succeeded;
            }
        } else if t.contains("** BUILD FAILED **")
            || t.contains("** TEST FAILED **")
            || t.starts_with("error: fatalError")
        {
            status = BuildStatus::Failed;
        }
        if let Some(marker) = CREDENTIAL_MARKERS.iter().find(|m| t.contains(**m)) {
            let e = Escalation::Credential {
                prompt: (*marker).to_owned(),
            };
            if !escalations.contains(&e) {
                escalations.push(e);
            }
        }
        if let Some(tc) = parse_test(t) {
            tests.push(tc);
            continue;
        }
        if let Some(d) = parse_location(t) {
            if !diagnostics.contains(&d) {
                diagnostics.push(d);
            }
        }
    }
    let errors = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warnings = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count();
    let tests_failed = tests.iter().filter(|t| !t.passed).count();
    if status == BuildStatus::Unknown && (errors > 0 || tests_failed > 0) {
        status = BuildStatus::Failed;
    }
    BuildReport {
        status,
        errors,
        warnings,
        tests_passed: tests.len() - tests_failed,
        tests_failed,
        tests,
        diagnostics,
        escalations,
    }
}

// ------------------------------------------------------------------------- MCP discovery

/// Workspace governance for Xcode MCP tools.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct McpPolicy {
    /// Tools the workspace allows (empty = read-only tools only).
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub allow_mutating: bool,
}

/// One discovered tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    pub mutating: bool,
}

/// Probes the Xcode MCP bridge.
pub trait McpProbe: Send + Sync + std::fmt::Debug {
    fn list_tools(&self) -> Result<Vec<McpTool>>;
}

/// The production probe: reports whether the bridge exists; tool listing happens through the
/// workspace's governed MCP client.
#[derive(Debug, Clone)]
pub struct XcrunMcpProbe {
    pub runner: Arc<dyn CommandRunner>,
}

impl McpProbe for XcrunMcpProbe {
    fn list_tools(&self) -> Result<Vec<McpTool>> {
        if !cfg!(target_os = "macos") || !self.runner.available("xcrun") {
            return Err(CuError::unavailable(
                "the Xcode MCP bridge requires macOS with Xcode installed",
            ));
        }
        let out = self
            .runner
            .run(&Invocation::new("xcrun", ["--find", "mcpbridge"]))?;
        if !out.success() {
            return Err(CuError::unavailable(
                "this Xcode does not ship an MCP bridge",
            ));
        }
        Err(CuError::unsupported(
            "the MCP bridge is present; its tools are listed through the workspace's governed MCP client",
        ))
    }
}

/// A fixed tool list (tests / fixtures).
#[derive(Debug, Clone)]
pub struct StaticMcpProbe(pub Vec<McpTool>);

impl McpProbe for StaticMcpProbe {
    fn list_tools(&self) -> Result<Vec<McpTool>> {
        Ok(self.0.clone())
    }
}

/// Discovery filtered by governance. Signing-related tools are never exposed.
pub fn discover_mcp(probe: &dyn McpProbe, policy: &McpPolicy) -> Value {
    match probe.list_tools() {
        Ok(tools) => {
            let classified: Vec<Value> = tools
                .into_iter()
                .map(|t| {
                    let signing = t.name.to_ascii_lowercase().contains("sign")
                        || t.name.to_ascii_lowercase().contains("provision");
                    let listed = policy.allowed_tools.is_empty() || policy.allowed_tools.contains(&t.name);
                    let allowed = !signing && listed && (!t.mutating || policy.allow_mutating);
                    let reason = if signing {
                        Some("signing is a human decision")
                    } else if !listed {
                        Some("not allowed by workspace policy")
                    } else if t.mutating && !policy.allow_mutating {
                        Some("mutating tools need workspace approval")
                    } else {
                        None
                    };
                    json!({"name": t.name, "mutating": t.mutating, "allowed": allowed, "reason": reason})
                })
                .collect();
            json!({"available": true, "tools": classified})
        }
        Err(e) => json!({"available": false, "reason": e.message, "code": e.code}),
    }
}

// ------------------------------------------------------------------------- service

/// Runs planned commands with admission / outcome audit.
pub struct XcodeService {
    runner: Arc<dyn CommandRunner>,
    probe: Arc<dyn McpProbe>,
    auditor: Auditor,
    log_root: PathBuf,
}

impl std::fmt::Debug for XcodeService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XcodeService").finish_non_exhaustive()
    }
}

/// Most output bytes kept for parsing.
const MAX_OUTPUT: usize = 8 * 1024 * 1024;

impl XcodeService {
    /// `log_root` is the daemon-owned directory that receives every build log.
    pub fn new(
        runner: Arc<dyn CommandRunner>,
        probe: Arc<dyn McpProbe>,
        auditor: Auditor,
        log_root: PathBuf,
    ) -> Self {
        XcodeService {
            runner,
            probe,
            auditor,
            log_root,
        }
    }

    pub fn capabilities(&self, policy: &McpPolicy) -> Value {
        json!({
            "xcodebuild": self.runner.available("xcodebuild"),
            "xcrun": self.runner.available("xcrun"),
            "swift": self.runner.available("swift"),
            "macos": cfg!(target_os = "macos"),
            "mcp": discover_mcp(self.probe.as_ref(), policy),
            "signing_changes": "always_escalated_to_human",
        })
    }

    /// Plans and (unless escalated) runs a command, returning the plan and parsed report.
    pub fn run(&self, thread_id: &str, plan: CommandPlan) -> Result<Value> {
        let action_id = format!("xc_{}", uuid::Uuid::new_v4().simple());
        if let Some(esc) = &plan.escalation {
            self.auditor.record(
                AuditEvent::new(
                    "XCODE.SIGNING.ESCALATED",
                    json!({"action_id": action_id, "escalation": esc, "binding": plan.binding}),
                )
                .tag("threadId", thread_id),
            );
            return Err(CuError::new(
                ErrorKind::Escalated,
                codes::HUMAN_ESCALATION,
                "signing changes are shown to the person and never auto-approved",
            )
            .with_data(json!({"action_id": action_id, "escalation": esc, "plan": plan.invocation.display()})));
        }
        if !self.runner.available(&plan.invocation.program) {
            return Err(CuError::unavailable(format!(
                "`{}` is not available on this host",
                plan.invocation.program
            )));
        }
        self.auditor.admit(
            AuditEvent::new(
                "XCODE.COMMAND.ADMITTED",
                json!({"action_id": action_id, "program": plan.invocation.program,
                       "binding": plan.binding, "mutating": plan.mutating}),
            )
            .tag("threadId", thread_id),
        )?;
        let out = self.runner.run(&plan.invocation);
        let (out, status) = match out {
            Ok(o) => {
                let s = o.status;
                (o, s)
            }
            Err(e) => {
                self.auditor.record(
                    AuditEvent::new(
                        "XCODE.COMMAND.FAILED",
                        json!({"action_id": action_id, "code": e.code}),
                    )
                    .tag("threadId", thread_id),
                );
                return Err(e);
            }
        };
        let mut text = out.combined_text();
        text.truncate(MAX_OUTPUT);
        let log_path = match &plan.binding.build_log {
            Some(label) => Some(write_log(
                &self.log_root,
                &format!("{label}-{action_id}.log"),
                &text,
            )?),
            None => None,
        };
        let report = parse_diagnostics(&text);
        for esc in &report.escalations {
            self.auditor.record(
                AuditEvent::new(
                    "XCODE.CREDENTIAL.ESCALATED",
                    json!({"action_id": action_id, "escalation": esc}),
                )
                .tag("threadId", thread_id),
            );
        }
        let ok = status == Some(0) && report.status != BuildStatus::Failed;
        self.auditor.record(
            AuditEvent::new(
                if ok {
                    "XCODE.COMMAND.COMPLETED"
                } else {
                    "XCODE.COMMAND.FAILED"
                },
                json!({"action_id": action_id, "exit": status, "errors": report.errors,
                       "warnings": report.warnings, "tests_failed": report.tests_failed}),
            )
            .tag("threadId", thread_id),
        );
        Ok(json!({
            "action_id": action_id,
            "invocation": plan.invocation,
            "binding": plan.binding,
            "build_log_path": log_path,
            "exit": status,
            "report": report,
            "needs_human": !report.escalations.is_empty(),
        }))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn target() -> XcodeTarget {
        XcodeTarget {
            workspace: None,
            project: Some(PathBuf::from("App/App.xcodeproj")),
            scheme: "App".into(),
            destination: Destination::Simulator {
                name: "iPhone 16".into(),
                os: None,
            },
            build_log: None,
        }
    }

    #[test]
    fn plans_typed_build() {
        let p = plan(
            Some(&target()),
            &XcodeCommand::Build {
                configuration: Some("Debug".into()),
            },
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(p.invocation.program, "xcodebuild");
        assert!(p
            .invocation
            .args
            .contains(&"platform=iOS Simulator,name=iPhone 16".to_owned()));
        assert_eq!(p.binding.scheme.as_deref(), Some("App"));
        assert!(p.escalation.is_none());
        let mut bad = target();
        bad.scheme = "-exec".into();
        assert!(plan(Some(&bad), &XcodeCommand::Clean, &[], &[]).is_err());
        assert!(plan(
            Some(&target()),
            &XcodeCommand::Clean,
            &[],
            &["-quiet".into()]
        )
        .is_err());
    }

    #[test]
    fn signing_always_escalates() {
        let p = plan(
            Some(&target()),
            &XcodeCommand::Build {
                configuration: None,
            },
            &[
                ("DEVELOPMENT_TEAM".into(), "ABCDE12345".into()),
                ("FUTURE_SIGNING_KNOB".into(), "x".into()),
                ("ONLY_ACTIVE_ARCH".into(), "YES".into()),
            ],
            &["-allowProvisioningUpdates".into()],
        )
        .unwrap();
        assert!(
            matches!(p.escalation, Some(Escalation::Signing { ref settings }) if settings.len() == 3)
        );
        // Tool-path and other unlisted overrides are refused, not passed through.
        for name in ["CC", "LD", "SWIFT_EXEC", "OTHER_LDFLAGS", "BUILD_DIR"] {
            let e = plan(
                Some(&target()),
                &XcodeCommand::Clean,
                &[(name.into(), "/tmp/x".into())],
                &[],
            )
            .unwrap_err();
            assert_eq!(e.code, codes::POLICY_REFUSED);
        }
        let mut t = target();
        t.build_log = Some("../../etc/x".into());
        assert_eq!(
            plan(Some(&t), &XcodeCommand::Clean, &[], &[])
                .unwrap_err()
                .code,
            codes::PATH_ESCAPE
        );
    }

    #[test]
    fn parses_diagnostics_and_tests() {
        let out = "\
/src/App/View.swift:12:5: error: cannot find 'foo' in scope
/src/App/Model.swift:3:1: warning: unused variable 'x'
Test Case '-[AppTests.AppTests testOK]' passed (0.001 seconds).
Test Case '-[AppTests.AppTests testBad]' failed (0.002 seconds).
✔ Test parses() passed after 0.001 seconds.
error: No signing certificate \"iOS Development\" found
** BUILD FAILED **
";
        let r = parse_diagnostics(out);
        assert_eq!(r.status, BuildStatus::Failed);
        assert_eq!(r.errors, 2);
        assert_eq!(r.warnings, 1);
        assert_eq!(r.diagnostics[0].line, Some(12));
        assert_eq!(r.diagnostics[0].column, Some(5));
        assert_eq!((r.tests_passed, r.tests_failed), (2, 1));
        assert_eq!(r.escalations.len(), 1);
    }

    #[test]
    fn mcp_discovery_is_governed() {
        let probe = StaticMcpProbe(vec![
            McpTool {
                name: "list_previews".into(),
                mutating: false,
            },
            McpTool {
                name: "run_build".into(),
                mutating: true,
            },
            McpTool {
                name: "update_signing".into(),
                mutating: true,
            },
        ]);
        let v = discover_mcp(&probe, &McpPolicy::default());
        let tools = v["tools"].as_array().unwrap();
        assert_eq!(tools[0]["allowed"], true);
        assert_eq!(tools[1]["allowed"], false);
        assert_eq!(tools[2]["allowed"], false);
        let v = discover_mcp(
            &probe,
            &McpPolicy {
                allowed_tools: vec![],
                allow_mutating: true,
            },
        );
        assert_eq!(v["tools"][1]["allowed"], true);
        assert_eq!(v["tools"][2]["allowed"], false);
    }
}
