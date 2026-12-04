//! Result types and the child's report: closed codes only, safe for events and logs.

use serde::{Deserialize, Serialize};

/// Closed reason codes. No paths, commands or hosts ever go in a code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// This OS or CPU has no backend.
    UnsupportedPlatform,
    /// `/usr/bin/bwrap` is missing.
    BwrapMissing,
    /// `/usr/bin/bwrap` is not root-owned, or it or a parent folder is writable by others.
    BwrapUntrusted,
    /// bwrap is there but could not create namespaces (for example AppArmor's
    /// `kernel.apparmor_restrict_unprivileged_userns`).
    NamespacesBlocked,
    /// The kernel has no Landlock, or an ABI older than the backend needs.
    LandlockUnsupported,
    /// The kernel refused the seccomp filter.
    SeccompUnsupported,
    /// The trampoline binary is missing, relative, or writable by others.
    TrampolineUntrusted,
    /// The self-test has not passed, so nothing can be verified.
    SelfTestFailed,
    /// Self-test: the probe wrote outside the run folder.
    SelfTestWriteEscaped,
    /// Self-test: the probe read the canary secret.
    SelfTestCanaryRead,
    /// Self-test: the probe connected out.
    SelfTestNetworkOpen,
    /// Self-test: the probe could use ptrace.
    SelfTestPtraceAllowed,
    /// Self-test: the probe could not do the allowed things (read and write in the run
    /// folder), so its result says nothing.
    SelfTestProbeBroken,
    /// A policy folder is missing, relative or not a folder.
    PolicyPathInvalid,
    /// The run or scratch folder is, or contains, home, the state root or a denied folder.
    PolicyExposesDenied,
    /// The scratch folder is not private (mode 0700, owned by this user).
    PolicyScratchNotPrivate,
    /// The working folder is outside the run and scratch folders.
    PolicyCwdOutside,
    /// The network mode is not supported yet.
    PolicyNetworkUnsupported,
    /// The run folder holds secret files and this level can't hide them.
    SecretsInRunFolder,
    /// The run folder is too big to scan for secret files.
    SecretScanTooLarge,
    /// The child sent no report in time.
    ReportMissing,
    /// The child's report could not be parsed.
    ReportMalformed,
    /// The report's nonce did not match this spawn.
    ReportNonceMismatch,
    /// The child does not have `NoNewPrivs`.
    NoNewPrivsMissing,
    /// The child's seccomp filters are missing.
    SeccompMissing,
    /// The child's Landlock ruleset is not fully enforced.
    LandlockMissing,
    /// The child is not in its own user, mount, pid, network and IPC namespaces.
    NamespacesMissing,
    /// Starting the process failed.
    Spawn,
}

impl Code {
    /// The snake-case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedPlatform => "unsupported_platform",
            Self::BwrapMissing => "bwrap_missing",
            Self::BwrapUntrusted => "bwrap_untrusted",
            Self::NamespacesBlocked => "namespaces_blocked",
            Self::LandlockUnsupported => "landlock_unsupported",
            Self::SeccompUnsupported => "seccomp_unsupported",
            Self::TrampolineUntrusted => "trampoline_untrusted",
            Self::SelfTestFailed => "self_test_failed",
            Self::SelfTestWriteEscaped => "self_test_write_escaped",
            Self::SelfTestCanaryRead => "self_test_canary_read",
            Self::SelfTestNetworkOpen => "self_test_network_open",
            Self::SelfTestPtraceAllowed => "self_test_ptrace_allowed",
            Self::SelfTestProbeBroken => "self_test_probe_broken",
            Self::PolicyPathInvalid => "policy_path_invalid",
            Self::PolicyExposesDenied => "policy_exposes_denied",
            Self::PolicyScratchNotPrivate => "policy_scratch_not_private",
            Self::PolicyCwdOutside => "policy_cwd_outside",
            Self::PolicyNetworkUnsupported => "policy_network_unsupported",
            Self::SecretsInRunFolder => "secrets_in_run_folder",
            Self::SecretScanTooLarge => "secret_scan_too_large",
            Self::ReportMissing => "report_missing",
            Self::ReportMalformed => "report_malformed",
            Self::ReportNonceMismatch => "report_nonce_mismatch",
            Self::NoNewPrivsMissing => "no_new_privs_missing",
            Self::SeccompMissing => "seccomp_missing",
            Self::LandlockMissing => "landlock_missing",
            Self::NamespacesMissing => "namespaces_missing",
            Self::Spawn => "spawn",
        }
    }
}

/// How strongly a spawn is confined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Linux: bwrap namespaces (mounts, pid, net, IPC) plus Landlock (best effort) plus
    /// seccomp.
    Full,
    /// Linux without usable bwrap: Landlock (ABI 3 or newer, required) plus seccomp, which
    /// also blocks every `socket()` call.
    Reduced,
}

impl Level {
    /// The snake-case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Reduced => "reduced",
        }
    }
}

/// The start-up self-test result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfTest {
    /// The level that passed, or `None` when none did.
    pub level: Option<Level>,
    /// Why each level that was tried did not pass, in order.
    pub failures: Vec<Code>,
}

impl SelfTest {
    /// `true` when a level passed.
    pub fn passed(&self) -> bool {
        self.level.is_some()
    }

    /// A failed self-test with one reason.
    pub fn failed(code: Code) -> Self {
        Self {
            level: None,
            failures: vec![code],
        }
    }
}

/// What a verified spawn confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    /// The level the child runs at.
    pub level: Level,
    /// The kernel's Landlock ABI, or 0 when Landlock is not there (only possible at
    /// [`Level::Full`]).
    pub landlock_abi: u8,
    /// How many seccomp filters the child has.
    pub seccomp_filters: u32,
    /// How many secret files in the run folder were hidden from the child.
    pub masked_secrets: usize,
}

/// Landlock's enforcement as the child saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandlockState {
    /// Every requested right is enforced.
    Full,
    /// Some rights are enforced.
    Partial,
    /// Not enforced.
    None,
}

/// The namespace ids of a process (the targets of `/proc/self/ns/*`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Namespaces {
    /// `user:[…]`.
    pub user: String,
    /// `mnt:[…]`.
    pub mnt: String,
    /// `pid:[…]`.
    pub pid: String,
    /// `net:[…]`.
    pub net: String,
    /// `ipc:[…]`.
    pub ipc: String,
}

impl Namespaces {
    /// `true` when every namespace is known on both sides and differs from `host`.
    pub fn all_differ_from(&self, host: &Namespaces) -> bool {
        let pairs = [
            (&self.user, &host.user),
            (&self.mnt, &host.mnt),
            (&self.pid, &host.pid),
            (&self.net, &host.net),
            (&self.ipc, &host.ipc),
        ];
        pairs
            .iter()
            .all(|(child, host)| !child.is_empty() && !host.is_empty() && child != host)
    }
}

/// The line prefix of the child's report.
pub const REPORT_PREFIX: &str = "tamma-sandbox-report-v1 ";

/// What the trampoline reports after it applied the sandbox and before it runs the command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildReport {
    /// The spawn's nonce, echoed back.
    pub nonce: String,
    /// `NoNewPrivs` from `/proc/self/status`.
    pub no_new_privs: bool,
    /// `Seccomp` mode from `/proc/self/status` (2 = filter).
    pub seccomp_mode: u8,
    /// `Seccomp_filters` from `/proc/self/status`.
    pub seccomp_filters: u32,
    /// Landlock's enforcement.
    pub landlock: LandlockState,
    /// The kernel's Landlock ABI (0 when none).
    pub landlock_abi: u8,
    /// The child's namespaces.
    pub namespaces: Namespaces,
    /// Set when the trampoline could not apply the sandbox.
    #[serde(default)]
    pub error: Option<Code>,
}

impl ChildReport {
    /// One report line, with its trailing newline.
    pub fn to_line(&self) -> String {
        let json = serde_json::to_string(self).unwrap_or_default();
        format!("{REPORT_PREFIX}{json}\n")
    }

    /// Parses one report line.
    pub fn parse_line(line: &str) -> Result<Self, Code> {
        let json = line
            .trim_end_matches('\n')
            .strip_prefix(REPORT_PREFIX)
            .ok_or(Code::ReportMalformed)?;
        serde_json::from_str(json).map_err(|_| Code::ReportMalformed)
    }

    /// Checks the report against what `level` needs. The minimum Landlock ABI for
    /// [`Level::Reduced`] is 3 (truncate is only handled from ABI 3 on).
    pub fn check(
        &self,
        nonce: &str,
        level: Level,
        min_filters: u32,
        host: &Namespaces,
    ) -> Result<Verification, Code> {
        if self.nonce != nonce {
            return Err(Code::ReportNonceMismatch);
        }
        if let Some(code) = self.error {
            return Err(code);
        }
        if !self.no_new_privs {
            return Err(Code::NoNewPrivsMissing);
        }
        if self.seccomp_mode != 2 || self.seccomp_filters < min_filters {
            return Err(Code::SeccompMissing);
        }
        match level {
            Level::Reduced => {
                if self.landlock != LandlockState::Full || self.landlock_abi < 3 {
                    return Err(Code::LandlockMissing);
                }
            }
            Level::Full => {
                if !self.namespaces.all_differ_from(host) {
                    return Err(Code::NamespacesMissing);
                }
            }
        }
        Ok(Verification {
            level,
            landlock_abi: self.landlock_abi,
            seccomp_filters: self.seccomp_filters,
            masked_secrets: 0,
        })
    }
}

/// `NoNewPrivs`, `Seccomp` and `Seccomp_filters` from the text of `/proc/self/status`.
pub fn parse_proc_status(text: &str) -> (bool, u8, u32) {
    let mut nnp = false;
    let mut mode = 0u8;
    let mut filters = 0u32;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key {
            "NoNewPrivs" => nnp = value == "1",
            "Seccomp" => mode = value.parse().unwrap_or(0),
            "Seccomp_filters" => filters = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    (nnp, mode, filters)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ns(tag: &str) -> Namespaces {
        Namespaces {
            user: format!("user:[{tag}1]"),
            mnt: format!("mnt:[{tag}2]"),
            pid: format!("pid:[{tag}3]"),
            net: format!("net:[{tag}4]"),
            ipc: format!("ipc:[{tag}5]"),
        }
    }

    fn report() -> ChildReport {
        ChildReport {
            nonce: "abc".into(),
            no_new_privs: true,
            seccomp_mode: 2,
            seccomp_filters: 3,
            landlock: LandlockState::Full,
            landlock_abi: 4,
            namespaces: ns("9"),
            error: None,
        }
    }

    #[test]
    fn status_parser_reads_the_three_fields() {
        let text = "Name:\tsh\nNoNewPrivs:\t1\nSeccomp:\t2\nSeccomp_filters:\t3\n";
        assert_eq!(parse_proc_status(text), (true, 2, 3));
        assert_eq!(parse_proc_status("Seccomp:\t0\n"), (false, 0, 0));
    }

    #[test]
    fn report_round_trips_and_rejects_junk() {
        let r = report();
        assert_eq!(ChildReport::parse_line(&r.to_line()), Ok(r));
        assert_eq!(
            ChildReport::parse_line("{\"nonce\":\"abc\"}"),
            Err(Code::ReportMalformed)
        );
        assert_eq!(
            ChildReport::parse_line("tamma-sandbox-report-v1 {"),
            Err(Code::ReportMalformed)
        );
    }

    #[test]
    fn check_fails_closed_on_each_missing_layer() {
        let host = ns("1");
        assert!(report().check("abc", Level::Full, 3, &host).is_ok());
        assert!(report().check("abc", Level::Reduced, 3, &host).is_ok());
        assert_eq!(
            report().check("xyz", Level::Full, 3, &host),
            Err(Code::ReportNonceMismatch)
        );
        let mut r = report();
        r.error = Some(Code::LandlockUnsupported);
        assert_eq!(
            r.check("abc", Level::Full, 3, &host),
            Err(Code::LandlockUnsupported)
        );
        let mut r = report();
        r.no_new_privs = false;
        assert_eq!(
            r.check("abc", Level::Full, 3, &host),
            Err(Code::NoNewPrivsMissing)
        );
        let mut r = report();
        r.seccomp_mode = 0;
        assert_eq!(
            r.check("abc", Level::Full, 3, &host),
            Err(Code::SeccompMissing)
        );
        assert_eq!(
            report().check("abc", Level::Full, 4, &host),
            Err(Code::SeccompMissing)
        );
        let mut r = report();
        r.landlock = LandlockState::Partial;
        assert_eq!(
            r.check("abc", Level::Reduced, 3, &host),
            Err(Code::LandlockMissing)
        );
        let mut r = report();
        r.landlock_abi = 2;
        assert_eq!(
            r.check("abc", Level::Reduced, 3, &host),
            Err(Code::LandlockMissing)
        );
        // Full mode doesn't need Landlock but does need every namespace.
        let mut r = report();
        r.landlock = LandlockState::None;
        r.landlock_abi = 0;
        assert!(r.check("abc", Level::Full, 3, &host).is_ok());
        let mut r = report();
        r.namespaces.net = host.net.clone();
        assert_eq!(
            r.check("abc", Level::Full, 3, &host),
            Err(Code::NamespacesMissing)
        );
        let mut r = report();
        r.namespaces.pid = String::new();
        assert_eq!(
            r.check("abc", Level::Full, 3, &host),
            Err(Code::NamespacesMissing)
        );
    }

    #[test]
    fn codes_are_snake_case() {
        assert_eq!(Code::SelfTestCanaryRead.as_str(), "self_test_canary_read");
        assert_eq!(
            serde_json::to_string(&Code::NamespacesBlocked)
                .ok()
                .as_deref(),
            Some("\"namespaces_blocked\"")
        );
    }
}
