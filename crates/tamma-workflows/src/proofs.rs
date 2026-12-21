//! Computed Proof-of-Done wire receipts and deterministic calculators (Epic D15-6, CT-4).
//!
//! Every proof receipt struct uses `#[serde(deny_unknown_fields)]` and carries **only** closed
//! enums, booleans, counts, numeric metrics, or validated 64-char lowercase SHA-256 hex digests —
//! never source code, file paths, diffs, credentials, or free-form text.
//!
//! Calculators parse real tool output fixtures (`lcov`, `cargo-llvm-cov`, `vitest`/Istanbul,
//! `cargo-mutants`, Stryker, benchmark samples, multi-run stability logs, DB migration dry-runs,
//! and general CLI tool runs) and discard all paths, stack traces, and raw output text before
//! producing a wire-safe receipt.

use std::fmt;

use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

/// Errors raised while computing or validating a proof-of-done receipt.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProofError {
    #[error("cannot parse {kind} output: {reason}")]
    Parse { kind: &'static str, reason: String },
    #[error("invalid proof wire payload: {0}")]
    WireRejected(String),
    #[error("proof receipt failed privacy/bounds validation: {0}")]
    Validation(String),
}

/// A validated 64-character lowercase SHA-256 hexadecimal digest.
///
/// Using a strict newtype instead of a bare `String` ensures wire deserialization rejects any
/// path, secret, or free-form text placed in `output_sha256`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Sha256Hex(String);

impl Sha256Hex {
    /// Parses a 64-char lowercase hex SHA-256 digest.
    pub fn parse(raw: impl Into<String>) -> Result<Self, ProofError> {
        let s = raw.into();
        if s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(s))
        } else {
            Err(ProofError::Validation(
                "output_sha256 must be exactly 64 lowercase hexadecimal characters".to_owned(),
            ))
        }
    }

    /// Computes the lowercase hex SHA-256 digest of `bytes`.
    pub fn digest(bytes: &[u8]) -> Self {
        let mut h = Sha256::new();
        h.update(bytes);
        Self(hex::encode(h.finalize()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Sha256Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Sha256Hex {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

/// Closed check classification carried by [`ToolProof`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCheckKind {
    TestSuite,
    Linter,
    IacPlan,
    SecurityScan,
    Probe,
    DiagramRender,
    SpecTrace,
    StatusSourceBacking,
}

/// Computed code coverage receipt (parsed from `lcov`, `cargo-llvm-cov`, or `vitest`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoverageProof {
    pub line_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_pct: Option<f64>,
    pub lines_covered: u64,
    pub lines_total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branches_covered: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branches_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_coverage_pct: Option<f64>,
    pub threshold_met: bool,
}

/// Computed mutation-testing receipt (parsed from `cargo-mutants` or Stryker).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutationProof {
    pub killed: u64,
    pub survived: u64,
    pub timeout: u64,
    pub total: u64,
    pub score_pct: f64,
}

/// Computed benchmark/latency delta receipt (before vs. after nanosecond timings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerfDeltaProof {
    pub baseline_p50_ns: u64,
    pub baseline_p95_ns: u64,
    pub baseline_mean_ns: f64,
    pub candidate_p50_ns: u64,
    pub candidate_p95_ns: u64,
    pub candidate_mean_ns: f64,
    pub delta_pct: f64,
    pub beyond_noise: bool,
    pub regression: bool,
    pub sample_count: u64,
}

/// Computed multi-run stability & race-cleanliness receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StabilityProof {
    pub runs: u64,
    pub passed: u64,
    pub failed: u64,
    /// Flake rate in basis points (`0..=10_000`, where `100` == `1.00%`).
    pub flake_rate_bps: u32,
    pub race_clean: bool,
}

/// Computed database migration & rollback integrity receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbProof {
    pub migration_count: u64,
    pub row_count_before: u64,
    pub row_count_after: u64,
    pub rollback_verified: bool,
}

/// Computed tool/gate execution receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolProof {
    pub check_kind: ToolCheckKind,
    pub exit_code: i32,
    pub passed_count: u64,
    pub failed_count: u64,
    pub duration_ms: u64,
    pub output_sha256: Sha256Hex,
}

/// Tagged wire envelope covering all 6 computed proof-of-done receipt kinds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "proof", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum ProofReceipt {
    Coverage(CoverageProof),
    Mutation(MutationProof),
    PerfDelta(PerfDeltaProof),
    Stability(StabilityProof),
    DbProof(DbProof),
    ToolProof(ToolProof),
}

impl ProofReceipt {
    /// Validates numeric bounds and privacy invariants for this receipt.
    pub fn validate(&self) -> Result<(), ProofError> {
        match self {
            Self::Coverage(c) => {
                check_pct("line_pct", c.line_pct)?;
                if let Some(b) = c.branch_pct {
                    check_pct("branch_pct", b)?;
                }
                if let Some(d) = c.diff_coverage_pct {
                    check_pct("diff_coverage_pct", d)?;
                }
                if c.lines_covered > c.lines_total {
                    return Err(ProofError::Validation(
                        "lines_covered exceeds lines_total".to_owned(),
                    ));
                }
                if let (Some(bc), Some(bt)) = (c.branches_covered, c.branches_total) {
                    if bc > bt {
                        return Err(ProofError::Validation(
                            "branches_covered exceeds branches_total".to_owned(),
                        ));
                    }
                }
            }
            Self::Mutation(m) => {
                check_pct("score_pct", m.score_pct)?;
                if m.killed
                    .saturating_add(m.survived)
                    .saturating_add(m.timeout)
                    != m.total
                {
                    return Err(ProofError::Validation(
                        "mutation total must equal killed + survived + timeout".to_owned(),
                    ));
                }
            }
            Self::PerfDelta(p) => {
                for (name, val) in [
                    ("baseline_mean_ns", p.baseline_mean_ns),
                    ("candidate_mean_ns", p.candidate_mean_ns),
                    ("delta_pct", p.delta_pct),
                ] {
                    if !val.is_finite() {
                        return Err(ProofError::Validation(format!("{name} must be finite")));
                    }
                }
                if p.sample_count == 0 {
                    return Err(ProofError::Validation(
                        "sample_count must be > 0".to_owned(),
                    ));
                }
            }
            Self::Stability(s) => {
                if s.passed.saturating_add(s.failed) != s.runs {
                    return Err(ProofError::Validation(
                        "stability runs must equal passed + failed".to_owned(),
                    ));
                }
                if s.flake_rate_bps > 10_000 {
                    return Err(ProofError::Validation(
                        "flake_rate_bps must be <= 10_000".to_owned(),
                    ));
                }
            }
            Self::DbProof(_) => {}
            Self::ToolProof(t) => {
                Sha256Hex::parse(t.output_sha256.as_str())?;
            }
        }
        Ok(())
    }
}

/// Strictly decodes and validates a wire-format [`ProofReceipt`] JSON payload.
///
/// Rejects unknown fields (`deny_unknown_fields`), held/known secret material, path-like strings,
/// and out-of-range numeric values.
pub fn decode_wire_proof_receipt(raw_json: &str) -> Result<ProofReceipt, ProofError> {
    if tamma_secrets::guard::content_has_secret(raw_json.as_bytes())
        || tamma_core::redact::redact_known_tokens(raw_json) != raw_json
    {
        return Err(ProofError::WireRejected(
            "wire proof payload contains credential/secret material".to_owned(),
        ));
    }
    let receipt: ProofReceipt =
        serde_json::from_str(raw_json).map_err(|e| ProofError::WireRejected(e.to_string()))?;
    receipt.validate()?;
    Ok(receipt)
}

// ---------------------------------------------------------------------------------------------
// Coverage calculators: lcov, cargo-llvm-cov, vitest
// ---------------------------------------------------------------------------------------------

/// Computes a [`CoverageProof`] from an LCOV tracefile (`SF:`, `LF:`, `LH:`, `BRF:`, `BRH:`,
/// `DA:`, `BRDA:`). Every `SF:` source path is discarded.
pub fn parse_lcov(
    output: &str,
    min_line_pct: f64,
    diff_coverage_pct: Option<f64>,
) -> Result<CoverageProof, ProofError> {
    let mut lines_total: u64 = 0;
    let mut lines_covered: u64 = 0;
    let mut branches_total: u64 = 0;
    let mut branches_covered: u64 = 0;
    let mut saw_lf_lh = false;
    let mut saw_brf_brh = false;

    let mut da_total: u64 = 0;
    let mut da_covered: u64 = 0;
    let mut brda_total: u64 = 0;
    let mut brda_covered: u64 = 0;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("LF:") {
            lines_total = lines_total.saturating_add(parse_u64(rest, "lcov", "LF")?);
            saw_lf_lh = true;
        } else if let Some(rest) = line.strip_prefix("LH:") {
            lines_covered = lines_covered.saturating_add(parse_u64(rest, "lcov", "LH")?);
            saw_lf_lh = true;
        } else if let Some(rest) = line.strip_prefix("BRF:") {
            branches_total = branches_total.saturating_add(parse_u64(rest, "lcov", "BRF")?);
            saw_brf_brh = true;
        } else if let Some(rest) = line.strip_prefix("BRH:") {
            branches_covered = branches_covered.saturating_add(parse_u64(rest, "lcov", "BRH")?);
            saw_brf_brh = true;
        } else if let Some(rest) = line.strip_prefix("DA:") {
            let mut parts = rest.split(',');
            let _line_no = parts.next();
            if let Some(hits_s) = parts.next() {
                let hits = parse_u64(hits_s, "lcov", "DA hits")?;
                da_total = da_total.saturating_add(1);
                if hits > 0 {
                    da_covered = da_covered.saturating_add(1);
                }
            }
        } else if let Some(rest) = line.strip_prefix("BRDA:") {
            let parts: Vec<&str> = rest.split(',').collect();
            if parts.len() >= 4 {
                brda_total = brda_total.saturating_add(1);
                if parts[3] != "-" && parts[3].parse::<u64>().unwrap_or(0) > 0 {
                    brda_covered = brda_covered.saturating_add(1);
                }
            }
        }
    }

    if !saw_lf_lh {
        lines_total = da_total;
        lines_covered = da_covered;
    }
    if !saw_brf_brh && brda_total > 0 {
        branches_total = brda_total;
        branches_covered = brda_covered;
        saw_brf_brh = true;
    }
    if lines_total == 0 {
        return Err(ProofError::Parse {
            kind: "lcov",
            reason: "no LF/LH or DA coverage records found".to_owned(),
        });
    }

    let line_pct = pct_round2(lines_covered, lines_total);
    let (branch_pct, bc, bt) = if saw_brf_brh && branches_total > 0 {
        (
            Some(pct_round2(branches_covered, branches_total)),
            Some(branches_covered),
            Some(branches_total),
        )
    } else {
        (None, None, None)
    };

    build_coverage_proof(
        line_pct,
        branch_pct,
        lines_covered,
        lines_total,
        bc,
        bt,
        diff_coverage_pct,
        min_line_pct,
    )
}

/// Computes a [`CoverageProof`] from `cargo llvm-cov` summary table output (`TOTAL` row).
///
/// Supports both the 3-group table (`Regions | Functions | Lines`) and the 4-group table
/// (`Regions | Functions | Lines | Branches`). All filenames are discarded.
pub fn parse_llvm_cov_summary(
    output: &str,
    min_line_pct: f64,
    diff_coverage_pct: Option<f64>,
) -> Result<CoverageProof, ProofError> {
    let total_line = output
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("TOTAL ") || l.starts_with("TOTAL\t"))
        .ok_or_else(|| ProofError::Parse {
            kind: "cargo-llvm-cov",
            reason: "missing TOTAL summary row".to_owned(),
        })?;

    let tokens: Vec<&str> = total_line.split_whitespace().collect();
    // Format:
    // TOTAL <reg_total> <reg_missed> <reg_pct%> <fn_total> <fn_missed> <fn_pct%>
    //       <line_total> <line_missed> <line_pct%> [<br_total> <br_missed> <br_pct%>]
    if tokens.len() < 10 {
        return Err(ProofError::Parse {
            kind: "cargo-llvm-cov",
            reason: format!(
                "expected at least 10 columns in TOTAL row, got {}",
                tokens.len()
            ),
        });
    }
    let lines_total = parse_u64(tokens[7], "cargo-llvm-cov", "lines total")?;
    let lines_missed = parse_u64(tokens[8], "cargo-llvm-cov", "lines missed")?;
    if lines_missed > lines_total || lines_total == 0 {
        return Err(ProofError::Parse {
            kind: "cargo-llvm-cov",
            reason: "invalid lines_total / lines_missed values".to_owned(),
        });
    }
    let lines_covered = lines_total - lines_missed;
    let line_pct = pct_round2(lines_covered, lines_total);

    let (branch_pct, bc, bt) = if tokens.len() >= 13 {
        let br_total = parse_u64(tokens[10], "cargo-llvm-cov", "branches total")?;
        let br_missed = parse_u64(tokens[11], "cargo-llvm-cov", "branches missed")?;
        if br_total > 0 && br_missed <= br_total {
            let br_covered = br_total - br_missed;
            (
                Some(pct_round2(br_covered, br_total)),
                Some(br_covered),
                Some(br_total),
            )
        } else {
            (None, None, None)
        }
    } else {
        (None, None, None)
    };

    build_coverage_proof(
        line_pct,
        branch_pct,
        lines_covered,
        lines_total,
        bc,
        bt,
        diff_coverage_pct,
        min_line_pct,
    )
}

/// Computes a [`CoverageProof`] from Vitest / Istanbul coverage output.
///
/// Accepts either the JSON `coverage-summary.json` (`{"total": {"lines": ..., "branches": ...}}`)
/// or the text summary table (`All files | % Stmts | % Branch | % Funcs | % Lines | ...`).
pub fn parse_vitest_coverage_summary(
    output: &str,
    min_line_pct: f64,
    diff_coverage_pct: Option<f64>,
) -> Result<CoverageProof, ProofError> {
    let trimmed = output.trim();
    if trimmed.starts_with('{') {
        let v: serde_json::Value =
            serde_json::from_str(trimmed).map_err(|e| ProofError::Parse {
                kind: "vitest-json",
                reason: e.to_string(),
            })?;
        let total = v.get("total").ok_or_else(|| ProofError::Parse {
            kind: "vitest-json",
            reason: "missing `total` object".to_owned(),
        })?;
        let lines = total.get("lines").ok_or_else(|| ProofError::Parse {
            kind: "vitest-json",
            reason: "missing `total.lines`".to_owned(),
        })?;
        let lines_total = lines
            .get("total")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| ProofError::Parse {
                kind: "vitest-json",
                reason: "missing `total.lines.total`".to_owned(),
            })?;
        let lines_covered = lines
            .get("covered")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| ProofError::Parse {
                kind: "vitest-json",
                reason: "missing `total.lines.covered`".to_owned(),
            })?;
        if lines_total == 0 || lines_covered > lines_total {
            return Err(ProofError::Parse {
                kind: "vitest-json",
                reason: "invalid `total.lines` counts".to_owned(),
            });
        }
        let line_pct = pct_round2(lines_covered, lines_total);
        let (branch_pct, bc, bt) = if let Some(br) = total.get("branches") {
            let br_total = br
                .get("total")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let br_covered = br
                .get("covered")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            if br_total > 0 && br_covered <= br_total {
                (
                    Some(pct_round2(br_covered, br_total)),
                    Some(br_covered),
                    Some(br_total),
                )
            } else {
                (None, None, None)
            }
        } else {
            (None, None, None)
        };
        return build_coverage_proof(
            line_pct,
            branch_pct,
            lines_covered,
            lines_total,
            bc,
            bt,
            diff_coverage_pct,
            min_line_pct,
        );
    }

    // Text table format: `All files | 91.66 | 85.00 | 88.88 | 92.50 |`
    let all_files = output
        .lines()
        .find(|l| l.trim_start().starts_with("All files"))
        .ok_or_else(|| ProofError::Parse {
            kind: "vitest",
            reason: "missing `All files` summary row".to_owned(),
        })?;
    let cols: Vec<&str> = all_files.split('|').map(str::trim).collect();
    if cols.len() < 5 {
        return Err(ProofError::Parse {
            kind: "vitest",
            reason: format!(
                "expected at least 5 columns in `All files` row, got {}",
                cols.len()
            ),
        });
    }
    let branch_pct = cols[2].parse::<f64>().ok().map(round2);
    let line_pct = cols[4]
        .parse::<f64>()
        .map(round2)
        .map_err(|_| ProofError::Parse {
            kind: "vitest",
            reason: format!("invalid line percentage `{}`", cols[4]),
        })?;
    // Text summary omits raw line counts; represent percentages cleanly on a 10_000-unit scale
    // if raw counts are absent so `lines_covered <= lines_total` remains exact.
    let lines_total: u64 = 10_000;
    let lines_covered = (line_pct * 100.0).round().clamp(0.0, 10_000.0) as u64;
    build_coverage_proof(
        line_pct,
        branch_pct,
        lines_covered,
        lines_total,
        None,
        None,
        diff_coverage_pct,
        min_line_pct,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_coverage_proof(
    line_pct: f64,
    branch_pct: Option<f64>,
    lines_covered: u64,
    lines_total: u64,
    branches_covered: Option<u64>,
    branches_total: Option<u64>,
    diff_coverage_pct: Option<f64>,
    min_line_pct: f64,
) -> Result<CoverageProof, ProofError> {
    let diff_pct = diff_coverage_pct.map(round2);
    let threshold_met = line_pct >= min_line_pct && diff_pct.is_none_or(|d| d >= min_line_pct);
    let proof = CoverageProof {
        line_pct,
        branch_pct,
        lines_covered,
        lines_total,
        branches_covered,
        branches_total,
        diff_coverage_pct: diff_pct,
        threshold_met,
    };
    ProofReceipt::Coverage(proof.clone()).validate()?;
    Ok(proof)
}

// ---------------------------------------------------------------------------------------------
// Mutation calculators: cargo-mutants, Stryker
// ---------------------------------------------------------------------------------------------

/// Computes a [`MutationProof`] from `cargo-mutants` summary output.
///
/// Parses either the summary line (`N mutants tested ...: X caught, Y missed, Z timeouts, ...`)
/// or per-mutant outcome lines (`CAUGHT`, `MISSED`, `TIMEOUT`). Discards all file paths and diffs.
///
/// `total = killed + survived + timeout` (unviable mutants are excluded from the denominator).
/// `score_pct = round2(killed * 100.0 / total)`.
pub fn parse_cargo_mutants(output: &str) -> Result<MutationProof, ProofError> {
    let caught_re = compile_re(r"\b(\d+)\s+caught\b")?;
    let missed_re = compile_re(r"\b(\d+)\s+missed\b")?;
    let timeout_re = compile_re(r"\b(\d+)\s+timeouts?\b")?;

    let summary_line = output.lines().find(|l| {
        l.contains("mutants tested")
            || (caught_re.is_match(l) && (missed_re.is_match(l) || timeout_re.is_match(l)))
    });

    let (killed, survived, timeout) = if let Some(line) = summary_line {
        let k = first_capture_u64(&caught_re, line).unwrap_or(0);
        let s = first_capture_u64(&missed_re, line).unwrap_or(0);
        let t = first_capture_u64(&timeout_re, line).unwrap_or(0);
        (k, s, t)
    } else {
        let mut k = 0u64;
        let mut s = 0u64;
        let mut t = 0u64;
        for line in output.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("CAUGHT ") || trimmed.contains(" ... caught") {
                k = k.saturating_add(1);
            } else if trimmed.starts_with("MISSED ") || trimmed.contains(" ... missed") {
                s = s.saturating_add(1);
            } else if trimmed.starts_with("TIMEOUT ") || trimmed.contains(" ... timeout") {
                t = t.saturating_add(1);
            }
        }
        (k, s, t)
    };

    let total = killed.saturating_add(survived).saturating_add(timeout);
    if total == 0 {
        return Err(ProofError::Parse {
            kind: "cargo-mutants",
            reason: "no caught/missed/timeout mutant counts found".to_owned(),
        });
    }
    let score_pct = pct_round2(killed, total);
    let proof = MutationProof {
        killed,
        survived,
        timeout,
        total,
        score_pct,
    };
    ProofReceipt::Mutation(proof.clone()).validate()?;
    Ok(proof)
}

/// Computes a [`MutationProof`] from Stryker CLI table or summary output.
///
/// Supports:
/// - Stryker summary table row (`All files | % score | # killed | # timeout | # survived | ...`)
/// - Stryker key/value summary (`Killed: N`, `Survived: M`, `Timeout: T`)
pub fn parse_stryker(output: &str) -> Result<MutationProof, ProofError> {
    if let Some(row) = output
        .lines()
        .find(|l| l.trim_start().starts_with("All files"))
    {
        let cols: Vec<&str> = row.split('|').map(str::trim).collect();
        // Stryker default clear-text table:
        // File | % score | # killed | # timeout | # survived | # no cov | # error
        // (some versions include `% score (covered)` as col 2; detect numeric integer columns)
        let ints: Vec<u64> = cols
            .iter()
            .skip(1)
            .filter_map(|c| {
                if !c.contains('.') {
                    c.parse::<u64>().ok()
                } else {
                    None
                }
            })
            .collect();
        if ints.len() >= 3 {
            let killed = ints[0];
            let timeout = ints[1];
            let survived = ints[2];
            let total = killed.saturating_add(survived).saturating_add(timeout);
            if total > 0 {
                let proof = MutationProof {
                    killed,
                    survived,
                    timeout,
                    total,
                    score_pct: pct_round2(killed, total),
                };
                ProofReceipt::Mutation(proof.clone()).validate()?;
                return Ok(proof);
            }
        }
    }

    let killed_re = compile_re(r"(?i)\bkilled\s*:\s*(\d+)")?;
    let survived_re = compile_re(r"(?i)\bsurvived\s*:\s*(\d+)")?;
    let timeout_re = compile_re(r"(?i)\btimeouts?\s*:\s*(\d+)")?;

    let killed = first_capture_u64(&killed_re, output).unwrap_or(0);
    let survived = first_capture_u64(&survived_re, output).unwrap_or(0);
    let timeout = first_capture_u64(&timeout_re, output).unwrap_or(0);
    let total = killed.saturating_add(survived).saturating_add(timeout);
    if total == 0 {
        return Err(ProofError::Parse {
            kind: "stryker",
            reason: "no Stryker mutation counts found".to_owned(),
        });
    }
    let proof = MutationProof {
        killed,
        survived,
        timeout,
        total,
        score_pct: pct_round2(killed, total),
    };
    ProofReceipt::Mutation(proof.clone()).validate()?;
    Ok(proof)
}

// ---------------------------------------------------------------------------------------------
// Performance delta calculator
// ---------------------------------------------------------------------------------------------

/// Computes a [`PerfDeltaProof`] from baseline and candidate latency samples (in nanoseconds).
///
/// `delta_pct` is `(candidate_mean - baseline_mean) / baseline_mean * 100.0` rounded to 2 decimal
/// places. `beyond_noise` is true when `|candidate_mean - baseline_mean| > baseline_stdev` (or
/// when baseline has zero variance and means differ). `regression` is true when
/// `delta_pct > max_regression_pct && beyond_noise`.
pub fn compute_perf_delta(
    baseline_samples_ns: &[u64],
    candidate_samples_ns: &[u64],
    max_regression_pct: f64,
) -> Result<PerfDeltaProof, ProofError> {
    if baseline_samples_ns.is_empty() || candidate_samples_ns.is_empty() {
        return Err(ProofError::Parse {
            kind: "perf_delta",
            reason: "baseline and candidate sample slices must be non-empty".to_owned(),
        });
    }
    let (base_p50, base_p95, base_mean, base_stdev) = summarize_samples(baseline_samples_ns);
    let (cand_p50, cand_p95, cand_mean, _cand_stdev) = summarize_samples(candidate_samples_ns);

    if base_mean <= 0.0 {
        return Err(ProofError::Validation(
            "baseline mean must be > 0 ns".to_owned(),
        ));
    }
    let delta_pct = round2(((cand_mean - base_mean) / base_mean) * 100.0);
    let diff = (cand_mean - base_mean).abs();
    let beyond_noise = if base_stdev > 0.0 {
        diff > base_stdev
    } else {
        diff > 0.0
    };
    let regression = delta_pct > max_regression_pct && beyond_noise;

    let proof = PerfDeltaProof {
        baseline_p50_ns: base_p50,
        baseline_p95_ns: base_p95,
        baseline_mean_ns: round2(base_mean),
        candidate_p50_ns: cand_p50,
        candidate_p95_ns: cand_p95,
        candidate_mean_ns: round2(cand_mean),
        delta_pct,
        beyond_noise,
        regression,
        sample_count: baseline_samples_ns.len().min(candidate_samples_ns.len()) as u64,
    };
    ProofReceipt::PerfDelta(proof.clone()).validate()?;
    Ok(proof)
}

/// Extracts nanosecond benchmark samples from `cargo bench` / Criterion-style output lines
/// (e.g. `1,250 ns/iter` or `time: [1.20 us 1.25 us 1.30 us]`). Discards benchmark names/paths.
pub fn parse_bench_samples_ns(output: &str) -> Result<Vec<u64>, ProofError> {
    let ns_iter_re = compile_re(r"([\d,]+(?:\.\d+)?)\s*(ns|us|µs|ms|s)/iter")?;
    let mut samples = Vec::new();
    for caps in ns_iter_re.captures_iter(output) {
        let num_str = caps[1].replace(',', "");
        if let Ok(val) = num_str.parse::<f64>() {
            let mult = match &caps[2] {
                "ns" => 1.0,
                "us" | "µs" => 1_000.0,
                "ms" => 1_000_000.0,
                "s" => 1_000_000_000.0,
                _ => 1.0,
            };
            samples.push((val * mult).round() as u64);
        }
    }
    if samples.is_empty() {
        return Err(ProofError::Parse {
            kind: "perf_delta",
            reason: "no benchmark duration samples found".to_owned(),
        });
    }
    Ok(samples)
}

fn summarize_samples(samples: &[u64]) -> (u64, u64, f64, f64) {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let p50 = percentile(&sorted, 50);
    let p95 = percentile(&sorted, 95);
    let n = sorted.len() as f64;
    let mean = sorted.iter().map(|&v| v as f64).sum::<f64>() / n;
    let variance = sorted
        .iter()
        .map(|&v| {
            let d = v as f64 - mean;
            d * d
        })
        .sum::<f64>()
        / n;
    (p50, p95, mean, variance.sqrt())
}

fn percentile(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    // Nearest-rank percentile on sorted slice.
    let rank = (pct * sorted.len()).div_ceil(100).saturating_sub(1);
    sorted[rank.min(sorted.len() - 1)]
}

// ---------------------------------------------------------------------------------------------
// Stability calculator
// ---------------------------------------------------------------------------------------------

/// Computes a [`StabilityProof`] from a sequence of per-run pass/fail booleans.
pub fn compute_stability(
    outcomes: &[bool],
    race_clean: bool,
) -> Result<StabilityProof, ProofError> {
    if outcomes.is_empty() {
        return Err(ProofError::Parse {
            kind: "stability",
            reason: "at least one run outcome is required".to_owned(),
        });
    }
    let runs = outcomes.len() as u64;
    let passed = outcomes.iter().filter(|&&ok| ok).count() as u64;
    let failed = runs - passed;
    let flake_rate_bps = ((failed as f64 * 10_000.0) / runs as f64).round() as u32;
    let proof = StabilityProof {
        runs,
        passed,
        failed,
        flake_rate_bps,
        race_clean,
    };
    ProofReceipt::Stability(proof.clone()).validate()?;
    Ok(proof)
}

/// Computes a [`StabilityProof`] from a multi-run runner log (e.g. `run 1: PASS`, `run 2: FAIL`),
/// setting `race_clean = false` if any race-detector warning appears. Discards all log text.
pub fn parse_stability_log(output: &str) -> Result<StabilityProof, ProofError> {
    let run_re = compile_re(r"(?i)\brun\s+\d+\s*[:\-]\s*(pass|passed|ok|fail|failed)\b")?;
    let mut outcomes = Vec::new();
    for line in output.lines() {
        if let Some(caps) = run_re.captures(line) {
            let token = caps[1].to_ascii_lowercase();
            outcomes.push(matches!(token.as_str(), "pass" | "passed" | "ok"));
        }
    }
    let race_clean = !(output.contains("WARNING: DATA RACE")
        || output.contains("WARNING: ThreadSanitizer")
        || output.contains("DATA RACE DETECTED"));
    compute_stability(&outcomes, race_clean)
}

// ---------------------------------------------------------------------------------------------
// Database migration calculator
// ---------------------------------------------------------------------------------------------

/// Computes a [`DbProof`] from migration runner / dry-run verification output.
///
/// Discards all SQL text, connection strings, table names, and file paths.
pub fn parse_db_migration_output(output: &str) -> Result<DbProof, ProofError> {
    let mig_re = compile_re(r"(?i)(?:migrations?_applied|migration_count)\s*[:=]\s*(\d+)")?;
    let applied_re = compile_re(r"(?i)\bapplied\s+(\d+)\s+migrations?\b")?;
    let before_re = compile_re(r"(?i)(?:rows?_before|row_count_before)\s*[:=]\s*(\d+)")?;
    let after_re = compile_re(r"(?i)(?:rows?_after|row_count_after)\s*[:=]\s*(\d+)")?;
    let rollback_re = compile_re(
        r"(?i)(?:rollback_verified|rollback)\s*[:=]\s*(true|false|ok|passed|verified|failed)",
    )?;

    let migration_count = first_capture_u64(&mig_re, output)
        .or_else(|| first_capture_u64(&applied_re, output))
        .ok_or_else(|| ProofError::Parse {
            kind: "db_proof",
            reason: "missing migration count".to_owned(),
        })?;
    let row_count_before =
        first_capture_u64(&before_re, output).ok_or_else(|| ProofError::Parse {
            kind: "db_proof",
            reason: "missing row_count_before".to_owned(),
        })?;
    let row_count_after =
        first_capture_u64(&after_re, output).ok_or_else(|| ProofError::Parse {
            kind: "db_proof",
            reason: "missing row_count_after".to_owned(),
        })?;
    let rollback_verified = rollback_re
        .captures(output)
        .map(|c| {
            matches!(
                c[1].to_ascii_lowercase().as_str(),
                "true" | "ok" | "passed" | "verified"
            )
        })
        .ok_or_else(|| ProofError::Parse {
            kind: "db_proof",
            reason: "missing rollback verification status".to_owned(),
        })?;

    let proof = DbProof {
        migration_count,
        row_count_before,
        row_count_after,
        rollback_verified,
    };
    ProofReceipt::DbProof(proof.clone()).validate()?;
    Ok(proof)
}

// ---------------------------------------------------------------------------------------------
// Generic tool/gate proof calculator
// ---------------------------------------------------------------------------------------------

/// Computes a [`ToolProof`] from a tool execution's exit code, duration, and raw output text.
///
/// Extracts `passed_count` and `failed_count` across Rust (`cargo test`), JS (`vitest`/`jest`),
/// and pytest/generic summary lines, hashes `raw_output` into `output_sha256`, and discards all
/// raw text, file paths, and secrets.
pub fn compute_tool_proof(
    check_kind: ToolCheckKind,
    exit_code: i32,
    duration_ms: u64,
    raw_output: &str,
) -> ToolProof {
    let output_sha256 = Sha256Hex::digest(raw_output.as_bytes());
    let (passed_count, failed_count) = extract_pass_fail_counts(raw_output);
    ToolProof {
        check_kind,
        exit_code,
        passed_count,
        failed_count,
        duration_ms,
        output_sha256,
    }
}

fn extract_pass_fail_counts(output: &str) -> (u64, u64) {
    // Pattern 1: `cargo test` summary (`test result: ok. 14 passed; 0 failed; ...`)
    if let Ok(re) = Regex::new(r"test result:\s*\w+\.\s*(\d+)\s+passed;\s*(\d+)\s+failed;") {
        let mut passed = 0u64;
        let mut failed = 0u64;
        let mut matched = false;
        for caps in re.captures_iter(output) {
            matched = true;
            passed = passed.saturating_add(caps[1].parse::<u64>().unwrap_or(0));
            failed = failed.saturating_add(caps[2].parse::<u64>().unwrap_or(0));
        }
        if matched {
            return (passed, failed);
        }
    }

    // Pattern 2: generic/vitest/pytest summary (`12 passed`, `2 failed`)
    let passed = Regex::new(r"(?i)\b(\d+)\s+passed\b")
        .ok()
        .and_then(|re| first_capture_u64(&re, output))
        .unwrap_or(0);
    let failed = Regex::new(r"(?i)\b(\d+)\s+failed\b")
        .ok()
        .and_then(|re| first_capture_u64(&re, output))
        .unwrap_or(0);
    (passed, failed)
}

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

fn compile_re(pattern: &str) -> Result<Regex, ProofError> {
    Regex::new(pattern).map_err(|e| ProofError::Parse {
        kind: "regex",
        reason: e.to_string(),
    })
}

fn first_capture_u64(re: &Regex, text: &str) -> Option<u64> {
    re.captures(text).and_then(|c| c[1].parse::<u64>().ok())
}

fn parse_u64(raw: &str, kind: &'static str, field: &str) -> Result<u64, ProofError> {
    raw.trim().parse::<u64>().map_err(|_| ProofError::Parse {
        kind,
        reason: format!("invalid integer for {field}: `{}`", raw.trim()),
    })
}

fn pct_round2(num: u64, den: u64) -> f64 {
    if den == 0 {
        0.0
    } else {
        round2((num as f64 * 100.0) / den as f64)
    }
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}

fn check_pct(name: &str, val: f64) -> Result<(), ProofError> {
    if !val.is_finite() || !(0.0..=100.0).contains(&val) {
        return Err(ProofError::Validation(format!(
            "{name} must be finite and within 0..=100 (got {val})"
        )));
    }
    Ok(())
}
