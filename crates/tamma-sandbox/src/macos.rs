//! macOS backend: `sandbox-exec` (Seatbelt) with a deny-by-default profile.
//!
//! `sandbox-exec` has been marked deprecated since macOS 10.8 but ships and works on every
//! macOS Tamma supports (checked again by the self-test on each start). Seatbelt is inherited
//! across `fork` and `exec` and cannot be lifted by the confined process.
//!
//! What the profile allows (everything else is denied):
//! - reading file metadata anywhere except denied paths, so path lookups work;
//! - reading the policy's read roots and the probe binary; never the deny rules;
//! - reading and writing the run and scratch folders, except writing the run's `.git`;
//! - writing `/dev/null`, `/dev/tty`, `/dev/fd/*`, ttys;
//! - `fork`/`exec`, signals and process info only within the same sandbox;
//! - a short list of system services (directory lookups, logging, notifications, trust
//!   evaluation); no keychain service, no DNS (`mDNSResponder`), no other IPC;
//! - outbound TCP only to `localhost` on the policy's allowed ports. No listening.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::backend::{Backend, BackendKind, ProbeLaunch, Unavailable};
use crate::policy::{Deny, Policy};

/// The only `sandbox-exec` used: never one found through `PATH` or a project.
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// System services a toolchain needs. No `com.apple.SecurityServer` / `securityd` (keychain),
/// no `com.apple.dnssd.service` (DNS).
const MACH_SERVICES: &[&str] = &[
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.notification_center",
    "com.apple.system.logger",
    "com.apple.logd",
    "com.apple.trustd.agent",
];

/// The Seatbelt backend.
#[derive(Debug, Clone)]
pub struct Seatbelt {
    tool: PathBuf,
}

impl Seatbelt {
    /// Uses `/usr/bin/sandbox-exec`.
    pub fn system() -> Self {
        Self {
            tool: PathBuf::from(SANDBOX_EXEC),
        }
    }
}

impl Backend for Seatbelt {
    fn kind(&self) -> BackendKind {
        BackendKind::Seatbelt
    }

    fn check_available(&self) -> Result<(), Unavailable> {
        match std::fs::metadata(&self.tool) {
            Ok(m) if m.is_file() => Ok(()),
            _ => Err(Unavailable::ToolMissing),
        }
    }

    fn wrap(&self, policy: &Policy, probe: ProbeLaunch) -> Result<Command, Unavailable> {
        let profile = render(policy, probe.program())?;
        let mut cmd = Command::new(&self.tool);
        cmd.arg("-p")
            .arg(profile)
            .arg(probe.program())
            .args(probe.args());
        Ok(cmd)
    }
}

/// The Seatbelt profile for `policy`. Later rules win over earlier ones, which is how the
/// policy's precedence is kept.
pub fn render(policy: &Policy, probe: &Path) -> Result<String, Unavailable> {
    let mut p = String::new();
    p.push_str("(version 1)\n(deny default)\n");
    p.push_str("(allow process-fork)\n(allow process-exec)\n");
    p.push_str("(allow signal (target same-sandbox))\n");
    p.push_str("(allow process-info* (target same-sandbox))\n");
    p.push_str("(allow sysctl-read)\n(allow ipc-posix-sem)\n(allow pseudo-tty)\n");
    p.push_str("(allow mach-lookup");
    for s in MACH_SERVICES {
        let _ = write!(p, " (global-name {})", lit_str(s)?);
    }
    p.push_str(")\n");

    // 2. Read roots (and metadata everywhere, for path lookups).
    p.push_str("(allow file-read-metadata)\n");
    p.push_str("(allow file-read* (literal \"/\")");
    for r in policy.read_roots() {
        let _ = write!(p, " (subpath {})", lit(r)?);
    }
    let _ = write!(p, " (literal {})", lit(probe)?);
    p.push_str(")\n");

    // 3. Deny rules, metadata included.
    p.push_str("(deny file-read*");
    for d in policy.deny_read() {
        match d {
            Deny::Path(path) => {
                let _ = write!(p, " (subpath {})", lit(path)?);
            }
            Deny::Prefix(path) => {
                let _ = write!(p, " (regex #\"^{}\")", regex_escape(path_str(path)?)?);
            }
            Deny::Name(name) => {
                let _ = write!(p, " (regex #\"/{}[^/]*$\")", regex_escape(name)?);
            }
        }
    }
    p.push_str(")\n");

    // 4. The run and scratch folders, and lookups of the folders above them.
    let roots = [policy.run_root(), policy.scratch()];
    let mut ancestors: Vec<PathBuf> = Vec::new();
    for r in roots
        .iter()
        .copied()
        .chain(policy.write_files().iter().map(PathBuf::as_path))
    {
        ancestors.extend(r.ancestors().skip(1).map(Path::to_path_buf));
    }
    ancestors.sort();
    ancestors.dedup();
    if !ancestors.is_empty() {
        p.push_str("(allow file-read-metadata");
        for a in ancestors {
            let _ = write!(p, " (literal {})", lit(&a)?);
        }
        p.push_str(")\n");
    }
    p.push_str("(allow file-read* file-write*");
    for r in roots {
        let _ = write!(p, " (subpath {})", lit(r)?);
    }
    p.push_str(")\n");

    // 5. Single writable files.
    if !policy.write_files().is_empty() {
        p.push_str("(allow file-read* file-write*");
        for f in policy.write_files() {
            let _ = write!(p, " (literal {})", lit(f)?);
        }
        p.push_str(")\n");
    }
    p.push_str(
        "(allow file-write-data file-ioctl (literal \"/dev/null\") (literal \"/dev/tty\") \
         (regex #\"^/dev/fd/[0-9]+$\") (regex #\"^/dev/ttys[0-9]+$\"))\n",
    );

    // 6. Unwritable paths inside the run folder.
    if !policy.deny_write().is_empty() {
        p.push_str("(deny file-write*");
        for d in policy.deny_write() {
            let _ = write!(p, " (subpath {})", lit(d)?);
        }
        p.push_str(")\n");
    }

    // 7. Network: nothing but loopback to the allowed ports.
    let ports = policy.network().allowed_ports();
    if !ports.is_empty() {
        p.push_str("(allow network-outbound");
        for port in ports {
            let _ = write!(p, " (remote ip \"localhost:{port}\")");
        }
        p.push_str(")\n");
    }
    Ok(p)
}

fn path_str(path: &Path) -> Result<&str, Unavailable> {
    path.to_str().ok_or(Unavailable::PolicyNotExpressible)
}

/// A Seatbelt string literal for `path`.
fn lit(path: &Path) -> Result<String, Unavailable> {
    lit_str(path_str(path)?)
}

/// A Seatbelt string literal. Text that would need escaping is refused rather than escaped.
fn lit_str(s: &str) -> Result<String, Unavailable> {
    if s.is_empty() || s.chars().any(|c| c == '"' || c == '\\' || c.is_control()) {
        return Err(Unavailable::PolicyNotExpressible);
    }
    Ok(format!("\"{s}\""))
}

/// `s` as a literal inside a Seatbelt `#"..."` regex.
fn regex_escape(s: &str) -> Result<String, Unavailable> {
    if s.chars().any(|c| c == '"' || c == '\\' || c.is_control()) {
        return Err(Unavailable::PolicyNotExpressible);
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if ".^$|()[]{}*+?".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_refuse_what_needs_escaping() {
        assert!(lit_str("/a/b c").is_ok());
        assert_eq!(lit_str("/a\"b"), Err(Unavailable::PolicyNotExpressible));
        assert_eq!(lit_str("/a\\b"), Err(Unavailable::PolicyNotExpressible));
        assert_eq!(lit_str("/a\nb"), Err(Unavailable::PolicyNotExpressible));
        assert_eq!(regex_escape("/h/.claude").unwrap(), "/h/\\.claude");
        assert_eq!(regex_escape("a+b(c)").unwrap(), "a\\+b\\(c\\)");
    }
}
