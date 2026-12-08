//! D2-6 resource telemetry and the self-healing maintenance engine.
//!
//! * [`process_memory`] samples this process's resident set size with safe, platform-native
//!   collectors (`/proc/self/status` on Linux, `ps` on macOS / BSD, `tasklist` on Windows).
//!   A sampling failure is an explicit unknown, never a guess.
//! * [`HealthEngine`] runs health checks and healing passes: SQLite WAL checkpointing
//!   (passive, escalating to truncate past a size threshold), the stale-lease expiry sweep and
//!   bounded-backoff retry of the native runtime's audit outbox. Every healing pass that did
//!   something is recorded as an audited `DAEMON.HEALTH.*` DCB event.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_store::{CheckpointMode, Store};

/// Resident memory of this process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProcessMemory {
    pub pid: u32,
    pub rss_bytes: Option<u64>,
    pub source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Samples the daemon's own RSS.
pub fn process_memory() -> ProcessMemory {
    let pid = std::process::id();
    match sample_rss(pid) {
        Ok((bytes, source)) => ProcessMemory {
            pid,
            rss_bytes: Some(bytes),
            source,
            reason: None,
        },
        Err((source, reason)) => ProcessMemory {
            pid,
            rss_bytes: None,
            source,
            reason: Some(reason),
        },
    }
}

/// Parses a `VmRSS:   1234 kB` line from `/proc/<pid>/status`.
pub fn parse_proc_status(status: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// Parses `ps -o rss=` output (kilobytes).
pub fn parse_ps_rss(out: &str) -> Option<u64> {
    out.trim().parse::<u64>().ok().map(|kb| kb * 1024)
}

/// Parses `tasklist /FO CSV /NH` output: `"tammad.exe","1234","Console","1","12,345 K"`.
pub fn parse_tasklist(out: &str) -> Option<u64> {
    let line = out.lines().find(|l| l.starts_with('"'))?;
    let mem = line.rsplit("\",\"").next()?.trim_matches('"');
    let digits: String = mem.chars().filter(char::is_ascii_digit).collect();
    digits.parse::<u64>().ok().map(|kb| kb * 1024)
}

type Sample = Result<(u64, &'static str), (&'static str, String)>;

#[cfg(target_os = "linux")]
fn sample_rss(_pid: u32) -> Sample {
    let status = std::fs::read_to_string("/proc/self/status")
        .map_err(|e| ("procfs", format!("read failed: {}", e.kind())))?;
    parse_proc_status(&status)
        .map(|b| (b, "procfs"))
        .ok_or(("procfs", "VmRSS missing".to_owned()))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn sample_rss(pid: u32) -> Sample {
    let out = tamma_core::process::Cmd::new("ps")
        .foldable()
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .map_err(|e| ("ps", format!("could not run ps: {}", e.kind())))?;
    if !out.status.success() {
        return Err(("ps", "ps exited unsuccessfully".to_owned()));
    }
    parse_ps_rss(&String::from_utf8_lossy(&out.stdout))
        .map(|b| (b, "ps"))
        .ok_or(("ps", "unexpected ps output".to_owned()))
}

#[cfg(windows)]
fn sample_rss(pid: u32) -> Sample {
    let filter = format!("PID eq {pid}");
    let out = tamma_core::process::Cmd::new("tasklist")
        .foldable()
        .args(["/FI", &filter, "/FO", "CSV", "/NH"])
        .output()
        .map_err(|e| ("tasklist", format!("could not run tasklist: {}", e.kind())))?;
    parse_tasklist(&String::from_utf8_lossy(&out.stdout))
        .map(|b| (b, "tasklist"))
        .ok_or(("tasklist", "unexpected tasklist output".to_owned()))
}

#[cfg(not(any(unix, windows)))]
fn sample_rss(_pid: u32) -> Sample {
    Err((
        "unavailable",
        "no RSS collector for this platform".to_owned(),
    ))
}

/// Self-healing thresholds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthConfig {
    /// WAL size that triggers a passive checkpoint.
    pub wal_passive_bytes: u64,
    /// WAL size that escalates to a TRUNCATE checkpoint.
    pub wal_truncate_bytes: u64,
    /// Background watchdog period (`None` disables it).
    pub watchdog_interval: Option<Duration>,
}

impl Default for HealthConfig {
    fn default() -> Self {
        HealthConfig {
            wal_passive_bytes: 4 * 1024 * 1024,
            wal_truncate_bytes: 32 * 1024 * 1024,
            watchdog_interval: Some(Duration::from_secs(60)),
        }
    }
}

/// One health finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub code: &'static str,
    pub detail: String,
    /// Whether a healing pass can fix it.
    pub healable: bool,
    /// What the person or an agent can do about it (low free space: the Free space flow).
    /// Never a path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<serde_json::Value>,
}

/// A requested healing pass.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HealRequest {
    /// Force a specific checkpoint mode (otherwise derived from the WAL size).
    #[serde(default)]
    pub checkpoint: Option<CheckpointMode>,
    /// Retry every outbox entry now, ignoring backoff.
    #[serde(default)]
    pub force_outbox: bool,
}

/// Shared engine state.
#[derive(Debug)]
pub struct HealthEngine {
    pub config: HealthConfig,
    runs: AtomicU64,
    heals: AtomicU64,
    last_heal: Mutex<Option<Value>>,
}

/// What the engine needs from the daemon.
#[derive(Debug)]
pub struct HealthInputs<'a> {
    pub store: &'a Store,
    pub native: Option<&'a tamma_computer_use::NativeRuntime>,
    pub context: Option<&'a tamma_context::ContextHandle>,
}

impl HealthEngine {
    pub fn new(config: HealthConfig) -> Self {
        HealthEngine {
            config,
            runs: AtomicU64::new(0),
            heals: AtomicU64::new(0),
            last_heal: Mutex::new(None),
        }
    }

    pub fn summary(&self) -> Value {
        json!({
            "watchdog_runs": self.runs.load(Ordering::Relaxed),
            "heals": self.heals.load(Ordering::Relaxed),
            "last_heal": self.last_heal.lock().map(|g| g.clone()).unwrap_or(None),
            "config": self.config,
        })
    }

    /// Evaluates health. `deep` adds `PRAGMA quick_check`.
    pub fn check(&self, inputs: &HealthInputs<'_>, deep: bool) -> Result<Vec<Finding>, String> {
        let mut findings = Vec::new();
        let wal = inputs.store.wal_bytes();
        if wal > self.config.wal_truncate_bytes {
            findings.push(Finding {
                code: "WAL_OVER_TRUNCATE_THRESHOLD",
                detail: format!("WAL is {wal} bytes"),
                healable: true,
                action: None,
            });
        } else if wal > self.config.wal_passive_bytes {
            findings.push(Finding {
                code: "WAL_OVER_PASSIVE_THRESHOLD",
                detail: format!("WAL is {wal} bytes"),
                healable: true,
                action: None,
            });
        }
        if let Some(native) = inputs.native {
            let expired = native.expired_pending();
            if expired > 0 {
                findings.push(Finding {
                    code: "STALE_LEASES",
                    detail: format!("{expired} grants / leases are past their deadline"),
                    healable: true,
                    action: None,
                });
            }
            let backlog = native.outbox_len();
            if backlog > 0 {
                findings.push(Finding {
                    code: "OUTBOX_BACKLOG",
                    detail: format!("{backlog} audit events wait for redelivery"),
                    healable: true,
                    action: None,
                });
            }
            let uncertain = native.counts().uncertain_effects;
            if uncertain > 0 {
                findings.push(Finding {
                    code: "UNCERTAIN_GUI_EFFECTS",
                    detail: format!("{uncertain} GUI effects need a person to reconcile them"),
                    healable: false,
                    action: None,
                });
            }
        }
        if let Some(warning) = inputs.context.and_then(|c| c.warning()) {
            findings.push(Finding {
                code: "CONTEXT_STORE_UNAVAILABLE",
                detail: format!("context store did not open: {warning}"),
                healable: false,
                action: None,
            });
        }
        if deep && !inputs.store.quick_check().map_err(|e| e.to_string())? {
            findings.push(Finding {
                code: "INTEGRITY_CHECK_FAILED",
                detail: "PRAGMA quick_check reported problems".to_owned(),
                healable: false,
                action: None,
            });
        }
        Ok(findings)
    }

    /// One healing pass. Returns the report (also recorded as `DAEMON.HEALTH.HEALED` when it
    /// did anything or was explicitly requested).
    pub fn heal(
        &self,
        inputs: &HealthInputs<'_>,
        req: &HealRequest,
        trigger: &str,
    ) -> Result<Value, String> {
        self.heal_with_checkpoint(inputs, req, trigger, |mode| inputs.store.checkpoint(mode))
    }

    fn heal_with_checkpoint(
        &self,
        inputs: &HealthInputs<'_>,
        req: &HealRequest,
        trigger: &str,
        mut run_checkpoint: impl FnMut(
            CheckpointMode,
        ) -> tamma_store::Result<tamma_store::CheckpointReport>,
    ) -> Result<Value, String> {
        let mut actions: Vec<&'static str> = Vec::new();
        let wal = inputs.store.wal_bytes();
        let mode = req.checkpoint.or(if wal > self.config.wal_truncate_bytes {
            Some(CheckpointMode::Truncate)
        } else if wal > self.config.wal_passive_bytes {
            Some(CheckpointMode::Passive)
        } else {
            None
        });
        let mut checkpoint = None;
        if let Some(mode) = mode {
            let mut report = run_checkpoint(mode).map_err(|e| e.to_string())?;
            // A truncate blocked by a reader degrades to a completed passive pass; the next
            // watchdog run retries the truncate.
            if report.busy && mode == CheckpointMode::Truncate {
                report = run_checkpoint(CheckpointMode::Passive).map_err(|e| e.to_string())?;
                actions.push("wal_checkpoint_truncate_deferred");
            }
            actions.push(match report.mode {
                CheckpointMode::Truncate => "wal_checkpoint_truncate",
                _ => "wal_checkpoint",
            });
            checkpoint = Some(report);
        }
        let (sweep, outbox) = match inputs.native {
            Some(native) => {
                let sweep = native.sweep_expired();
                if sweep.browser_grants_expired + sweep.computer_leases_expired > 0 {
                    actions.push("stale_lease_sweep");
                }
                let outbox = native.retry_outbox(req.force_outbox);
                if outbox.delivered > 0 {
                    actions.push("outbox_retry");
                }
                (Some(sweep), Some(outbox))
            }
            None => (None, None),
        };
        let report = json!({
            "trigger": trigger,
            "actions": actions,
            "checkpoint": checkpoint,
            "sweep": sweep,
            "outbox": outbox,
            "at": tamma_core::now_rfc3339(),
        });
        let explicit = trigger != "watchdog";
        if explicit || !actions.is_empty() {
            self.heals.fetch_add(1, Ordering::Relaxed);
            crate::ipc::record_event(inputs.store, "DAEMON.HEALTH.HEALED", report.clone(), &[]);
            if let Ok(mut g) = self.last_heal.lock() {
                *g = Some(report.clone());
            }
        }
        Ok(report)
    }

    /// The watchdog body: check, then heal only what is healable.
    pub fn watchdog_tick(&self, inputs: &HealthInputs<'_>) {
        self.runs.fetch_add(1, Ordering::Relaxed);
        match self.check(inputs, false) {
            Ok(findings) if findings.iter().any(|f| f.healable) => {
                if let Err(e) = self.heal(inputs, &HealRequest::default(), "watchdog") {
                    tracing::warn!(error = %e, "self-healing pass failed");
                    crate::ipc::record_event(
                        inputs.store,
                        "DAEMON.HEALTH.DEGRADED",
                        json!({"trigger": "watchdog", "error": e}),
                        &[],
                    );
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "health check failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    mod checkpoints;

    #[test]
    fn parses_platform_outputs() {
        assert_eq!(
            parse_proc_status("Name: tammad\nVmRSS:\t  2048 kB\n"),
            Some(2048 * 1024)
        );
        assert_eq!(parse_ps_rss(" 12345\n"), Some(12345 * 1024));
        assert_eq!(
            parse_tasklist("\"tammad.exe\",\"42\",\"Console\",\"1\",\"12,345 K\"\r\n"),
            Some(12345 * 1024)
        );
        assert_eq!(parse_ps_rss("garbage"), None);
    }

    #[test]
    fn samples_own_memory_or_reports_unknown() {
        let m = process_memory();
        assert_eq!(m.pid, std::process::id());
        assert!(m.rss_bytes.is_some() || m.reason.is_some());
    }
}
