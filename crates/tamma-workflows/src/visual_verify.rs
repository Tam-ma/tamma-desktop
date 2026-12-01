//! Visual UI testing verify stage run by the `tester` role.
//!
//! Runs the project's configured preview/dev command or URL inside the `tamma-computer-use`
//! browser broker **headlessly** (`BackendKind::HeadlessChromium` + ephemeral profile, never a
//! visible window or hidden visible tab).
//!
//! Checks:
//! - broken layout (overflow, overlap, off-screen elements, zero-size or invisible interactive elements);
//! - console errors (including uncaught exceptions);
//! - broken links and broken images;
//! - basic interactions named in the plan / acceptance criteria / test spec (`click`, `type`, `navigate`);
//! - WCAG AA contrast where foreground and solid background colors can be measured.
//!
//! Screenshot artifacts are saved strictly under the workflow run's artifacts folder
//! (`<workflows_dir>/artifacts/<workflow_id>/visual-verify/`), never inside the project repo or
//! worktree. Failing visual checks set `blocks_completion: true` and emit
//! `WORKFLOW.VISUAL_VERIFY.COMPLETED` for the review step and the completion check.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_computer_use::browser::{BackendKind, BrowserBroker, PageVisualAudit};
use tamma_computer_use::redact::{scrub_text, strip_url_credentials};
use tamma_decide::StageKind;

use crate::decision::{
    action_entry_from_catalog, emit_decision_audit, AbstractContext, ActionRef, ChoiceId,
    ChoiceSet, DecisionCounts, DecisionKind, DecisionModule, DecisionOutcome, DecisionReason,
    DecisionRequest, LocalContext, NoopAuditSink, RulesDecider,
};
use crate::engine::WorkflowRow;
use crate::error::{Result, WorkflowError};
use crate::governance::shipped_catalog;
use crate::service::Workflows;

/// Workflow role that owns visual UI verification (never a provider).
pub const VISUAL_VERIFY_ROLE: &str = "tester";

/// Governance action id for the visual verify step (provisional browser automation level).
pub const ACTION_VISUAL_VERIFY: &str = "agent-action:visual-verify";
/// Governance action id for opening/navigating a page headlessly (provisional).
pub const ACTION_BROWSER_OPEN: &str = "tool:browser.open";
/// Governance action id for clicking an element headlessly (provisional).
pub const ACTION_BROWSER_CLICK: &str = "tool:browser.click";
/// Governance action id for typing into an element headlessly (provisional).
pub const ACTION_BROWSER_TYPE: &str = "tool:browser.type";
/// Governance action id for capturing a screenshot headlessly (provisional).
pub const ACTION_BROWSER_SCREENSHOT: &str = "tool:browser.screenshot";

/// DCB event emitted whenever the visual verify step completes (passed, failed, or skipped).
pub const EVENT_VISUAL_VERIFY_COMPLETED: &str = "WORKFLOW.VISUAL_VERIFY.COMPLETED";

const MAX_FINDINGS: usize = 40;
const PREVIEW_START_TIMEOUT: Duration = Duration::from_secs(15);

/// Per-project activation mode for visual UI testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualVerifyMode {
    /// Enabled automatically when a web/desktop UI is detected or the plan asks for it.
    #[default]
    Auto,
    /// Always enabled for this project.
    Enabled,
    /// Explicitly disabled for this project.
    Disabled,
}

impl VisualVerifyMode {
    pub fn parse_value(v: &Value) -> Self {
        if let Some(b) = v.as_bool() {
            return if b { Self::Enabled } else { Self::Disabled };
        }
        if let Some(s) = v.as_str() {
            return match s.trim().to_ascii_lowercase().as_str() {
                "enabled" | "true" | "on" => Self::Enabled,
                "disabled" | "false" | "off" => Self::Disabled,
                _ => Self::Auto,
            };
        }
        if let Some(obj) = v.as_object() {
            if let Some(enabled) = obj.get("enabled") {
                return Self::parse_value(enabled);
            }
            if let Some(mode) = obj.get("mode") {
                return Self::parse_value(mode);
            }
        }
        Self::Auto
    }
}

/// Result of scanning a repository for a web or desktop front end.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiDetection {
    pub has_ui: bool,
    pub signals: Vec<String>,
}

const UI_PACKAGES: &[&str] = &[
    "react",
    "react-dom",
    "vue",
    "svelte",
    "@sveltejs/kit",
    "next",
    "nuxt",
    "vite",
    "@angular/core",
    "solid-js",
    "preact",
    "astro",
    "electron",
    "@tauri-apps/api",
    "@tauri-apps/cli",
    "lit",
    "qwik",
];

const UI_MARKER_FILES: &[&str] = &[
    "index.html",
    "public/index.html",
    "src/index.html",
    "vite.config.ts",
    "vite.config.js",
    "vite.config.mjs",
    "next.config.js",
    "next.config.mjs",
    "next.config.ts",
    "nuxt.config.ts",
    "nuxt.config.js",
    "svelte.config.js",
    "svelte.config.ts",
    "astro.config.mjs",
    "astro.config.ts",
    "angular.json",
    "webpack.config.js",
    "src-tauri/tauri.conf.json",
    "electron.vite.config.ts",
    "electron.vite.config.js",
    "capacitor.config.ts",
    "capacitor.config.json",
];

/// Read-only detection of whether `repo` has a web or desktop UI front end.
pub fn detect_project_ui(repo: &Path) -> UiDetection {
    let mut signals = Vec::new();
    inspect_ui_dir(repo, "", &mut signals);

    // Bounded shallow check for common monorepo UI folders (apps/*, web, frontend, client, ui).
    for sub in ["web", "frontend", "client", "ui"] {
        let dir = repo.join(sub);
        if dir.is_dir() {
            inspect_ui_dir(&dir, sub, &mut signals);
        }
    }
    let apps_dir = repo.join("apps");
    if let Ok(entries) = std::fs::read_dir(&apps_dir) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names.into_iter().take(16) {
            inspect_ui_dir(&apps_dir.join(&name), &format!("apps/{name}"), &mut signals);
        }
    }

    UiDetection {
        has_ui: !signals.is_empty(),
        signals,
    }
}

fn inspect_ui_dir(dir: &Path, prefix: &str, signals: &mut Vec<String>) {
    let label = |name: &str| {
        if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        }
    };
    for marker in UI_MARKER_FILES {
        if dir.join(marker).is_file() {
            signals.push(label(marker));
            return;
        }
    }
    let pkg_path = dir.join("package.json");
    if let Ok(bytes) = std::fs::read(&pkg_path) {
        if let Ok(pkg) = serde_json::from_slice::<Value>(&bytes) {
            for section in ["dependencies", "devDependencies"] {
                if let Some(deps) = pkg[section].as_object() {
                    for ui_pkg in UI_PACKAGES {
                        if deps.contains_key(*ui_pkg) {
                            signals.push(format!("{}:{ui_pkg}", label("package.json")));
                            return;
                        }
                    }
                }
            }
            if let Some(scripts) = pkg["scripts"].as_object() {
                for script in ["dev", "preview"] {
                    if scripts
                        .get(script)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                    {
                        signals.push(format!("{}:scripts.{script}", label("package.json")));
                        return;
                    }
                }
            }
        }
    }
}

/// Returns true when the plan, test spec, or issue brief explicitly requests visual/UI testing.
pub fn plan_requests_visual_verify(
    plan: &Value,
    test_spec: Option<&Value>,
    brief: Option<&str>,
) -> bool {
    if plan["visual_verify"] == true
        || plan["visualVerify"] == true
        || plan["visual_interactions"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        || plan["ui_checks"].as_array().is_some_and(|a| !a.is_empty())
    {
        return true;
    }
    const KEYWORDS: &[&str] = &[
        "visual test",
        "visual verify",
        "visual verification",
        "visual check",
        "ui test",
        "ui verification",
        "screenshot",
        "browser test",
        "layout check",
        "broken layout",
        "wcag",
        "contrast check",
        "check screens",
        "check the app's screens",
        "verify ui",
    ];
    let matches_text = |s: &str| {
        let lower = s.to_ascii_lowercase();
        KEYWORDS.iter().any(|k| lower.contains(k))
    };
    if brief.is_some_and(matches_text) {
        return true;
    }
    if plan["summary"].as_str().is_some_and(matches_text) {
        return true;
    }
    if let Some(tasks) = plan["tasks"].as_array() {
        for task in tasks {
            for field in ["title", "description"] {
                if task[field].as_str().is_some_and(matches_text) {
                    return true;
                }
            }
            if let Some(criteria) = task["acceptanceCriteria"].as_array() {
                if criteria.iter().filter_map(Value::as_str).any(matches_text) {
                    return true;
                }
            }
        }
    }
    if let Some(spec) = test_spec {
        if let Some(cases) = spec["cases"].as_array() {
            for case in cases {
                for field in ["behavior", "expected"] {
                    if case[field].as_str().is_some_and(matches_text) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Basic interaction kind executed during visual UI testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionKind {
    Click,
    Type,
    Navigate,
}

/// One interaction step derived from the plan, acceptance criteria, or explicit config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualInteraction {
    pub kind: InteractionKind,
    /// Accessible element name/label/role (for `click`/`type`) or URL/path (for `navigate`).
    pub target: String,
    /// Text to enter (for `type`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Optional expected text visible on the page after the interaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_text: Option<String>,
    /// Optional human-friendly state label for the screenshot filename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Extracts basic interactions (`click`, `type`, `navigate`) from workflow params, plan, or test spec.
pub fn extract_interactions(
    params: &Value,
    plan: &Value,
    test_spec: Option<&Value>,
) -> Vec<VisualInteraction> {
    let mut out = Vec::new();
    for candidate in [
        params["visual_verify"].get("interactions"),
        params["input"].get("visual_interactions"),
        plan.get("visual_interactions"),
        plan.get("interactions"),
        test_spec.and_then(|s| s.get("interactions")),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(list) = serde_json::from_value::<Vec<VisualInteraction>>(candidate.clone()) {
            out.extend(list);
        }
    }
    if !out.is_empty() {
        out.truncate(16);
        return out;
    }

    // Parse simple declarative phrases from plan tasks / acceptance criteria / test spec:
    // e.g. `type "hello" into "Name"`, `click "Submit"`, `navigate "/settings"`.
    let mut lines = Vec::new();
    if let Some(tasks) = plan["tasks"].as_array() {
        for task in tasks {
            for field in ["title", "description"] {
                if let Some(s) = task[field].as_str() {
                    lines.push(s.to_owned());
                }
            }
            if let Some(criteria) = task["acceptanceCriteria"].as_array() {
                for c in criteria.iter().filter_map(Value::as_str) {
                    lines.push(c.to_owned());
                }
            }
        }
    }
    if let Some(cases) = test_spec.and_then(|s| s["cases"].as_array()) {
        for case in cases {
            if let Some(s) = case["behavior"].as_str() {
                lines.push(s.to_owned());
            }
        }
    }
    for line in &lines {
        parse_declarative_interactions(line, &mut out);
        if out.len() >= 12 {
            break;
        }
    }
    out.truncate(12);
    out
}

fn parse_declarative_interactions(text: &str, out: &mut Vec<VisualInteraction>) {
    static TYPE_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)\btype\s+"([^"]{1,120})"\s+(?:into|in)\s+"([^"]{1,120})""#)
            .expect("type regex compiles")
    });
    static CLICK_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)\bclick\s+"([^"]{1,120})""#).expect("click regex compiles")
    });
    static NAV_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)\bnavigate\s+(?:to\s+)?"([^"]{1,200})""#)
            .expect("navigate regex compiles")
    });
    for cap in TYPE_RE.captures_iter(text) {
        out.push(VisualInteraction {
            kind: InteractionKind::Type,
            target: cap[2].to_owned(),
            value: Some(cap[1].to_owned()),
            expect_text: None,
            label: None,
        });
    }
    for cap in CLICK_RE.captures_iter(text) {
        out.push(VisualInteraction {
            kind: InteractionKind::Click,
            target: cap[1].to_owned(),
            value: None,
            expect_text: None,
            label: None,
        });
    }
    for cap in NAV_RE.captures_iter(text) {
        out.push(VisualInteraction {
            kind: InteractionKind::Navigate,
            target: cap[1].to_owned(),
            value: None,
            expect_text: None,
            label: None,
        });
    }
}

/// Pass/fail status of one visual check category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckStatus {
    pub passed: bool,
    pub issue_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executed_count: Option<usize>,
}

/// Per-check breakdown produced by visual UI verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualChecks {
    pub layout: CheckStatus,
    pub console_errors: CheckStatus,
    pub broken_links: CheckStatus,
    pub broken_images: CheckStatus,
    pub interactions: CheckStatus,
    pub contrast: CheckStatus,
}

impl VisualChecks {
    pub fn all_passed(&self) -> bool {
        self.layout.passed
            && self.console_errors.passed
            && self.broken_links.passed
            && self.broken_images.passed
            && self.interactions.passed
            && self.contrast.passed
    }

    fn skipped() -> Self {
        let ok = CheckStatus {
            passed: true,
            issue_count: 0,
            measured_count: None,
            executed_count: None,
        };
        VisualChecks {
            layout: ok.clone(),
            console_errors: ok.clone(),
            broken_links: ok.clone(),
            broken_images: ok.clone(),
            interactions: ok.clone(),
            contrast: ok,
        }
    }
}

/// One short, non-secret visual finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualFinding {
    pub check: String,
    pub severity: String,
    pub message: String,
}

/// Metadata for one screenshot saved under the run's artifacts folder (outside the repo).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenshotArtifact {
    pub state: String,
    pub filename: String,
    /// Relative path inside `TAMMA_HOME/workflows` (never leaks host absolute paths in events).
    pub artifact_rel_path: String,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub sha256: String,
}

/// Structured result produced by the `visual_verify` workflow stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualVerifyResult {
    pub passed: bool,
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
    /// True whenever visual checks ran and failed; consumed by review and completion checks.
    pub blocks_completion: bool,
    /// Always `"tester"`, never a provider name.
    pub role: String,
    pub backend: String,
    pub headless: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub checks: VisualChecks,
    pub findings: Vec<VisualFinding>,
    pub screenshots: Vec<ScreenshotArtifact>,
    pub artifacts_dir_rel: String,
    pub governed_actions: Vec<String>,
}

impl VisualVerifyResult {
    pub fn skipped_result(workflow_id: &str, reason: &str) -> Self {
        VisualVerifyResult {
            passed: true,
            skipped: true,
            skip_reason: Some(reason.to_owned()),
            blocks_completion: false,
            role: VISUAL_VERIFY_ROLE.to_owned(),
            backend: BackendKind::HeadlessChromium.as_str().to_owned(),
            headless: true,
            url: None,
            checks: VisualChecks::skipped(),
            findings: Vec::new(),
            screenshots: Vec::new(),
            artifacts_dir_rel: artifacts_rel_dir(workflow_id),
            governed_actions: Vec::new(),
        }
    }

    pub fn event_status(&self) -> &'static str {
        if self.skipped {
            "skipped"
        } else if self.passed {
            "passed"
        } else {
            "failed"
        }
    }
}

/// Relative artifacts directory inside `TAMMA_HOME/workflows` for one workflow run.
pub fn artifacts_rel_dir(workflow_id: &str) -> String {
    format!("artifacts/{workflow_id}/visual-verify")
}

/// Formats a concise visual-verification summary injected into the `diff_review` stage.
pub fn format_review_brief(result: &VisualVerifyResult) -> String {
    if result.skipped {
        return format!(
            "Visual UI verification (role: {}): skipped ({}).",
            result.role,
            result.skip_reason.as_deref().unwrap_or("not applicable")
        );
    }
    let verdict = if result.passed {
        "PASSED"
    } else {
        "FAILED (blocks completion)"
    };
    let mut lines = vec![format!(
        "Visual UI verification (role: {}, headless {}): {} — layout={}, console_errors={}, broken_links={}, broken_images={}, interactions={}, contrast={}, screenshots={}.",
        result.role,
        result.backend,
        verdict,
        if result.checks.layout.passed { "pass" } else { "fail" },
        if result.checks.console_errors.passed { "pass" } else { "fail" },
        if result.checks.broken_links.passed { "pass" } else { "fail" },
        if result.checks.broken_images.passed { "pass" } else { "fail" },
        if result.checks.interactions.passed { "pass" } else { "fail" },
        if result.checks.contrast.passed { "pass" } else { "fail" },
        result.screenshots.len(),
    )];
    for f in result.findings.iter().take(10) {
        lines.push(format!("- [{}] {}", f.check, f.message));
    }
    if !result.screenshots.is_empty() {
        let refs: Vec<&str> = result
            .screenshots
            .iter()
            .map(|s| s.artifact_rel_path.as_str())
            .collect();
        lines.push(format!("Screenshot artifacts: {}", refs.join(", ")));
    }
    lines.join("\n")
}

/// Returns a structured completion-blocker descriptor when visual verification failed.
pub fn completion_blocker(wf: &WorkflowRow) -> Option<Value> {
    let out = wf.outputs.get("visual_verify")?;
    if out["blocks_completion"].as_bool() != Some(true) {
        return None;
    }
    let findings = out["findings"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| f["message"].as_str())
                .take(5)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let reason = if findings.is_empty() {
        "Visual UI checks failed.".to_owned()
    } else {
        format!("Visual UI checks failed: {}", findings.join("; "))
    };
    Some(json!({
        "kind": "visual_verify",
        "stage_id": "visual_verify",
        "role": out["role"].as_str().unwrap_or(VISUAL_VERIFY_ROLE),
        "blocks_completion": true,
        "finding_count": out["findings"].as_array().map_or(0, Vec::len),
        "reason": reason,
    }))
}

/// True when the workflow's visual UI check failed and blocks completion ("done").
pub fn blocks_completion(wf: &WorkflowRow) -> bool {
    completion_blocker(wf).is_some()
}

/// Guard that stops a spawned preview server or in-process static loopback server on drop.
enum AppUnderTest {
    ExternalUrl,
    PreviewProcess {
        child: Child,
    },
    StaticServer {
        stop: Arc<AtomicBool>,
        addr: std::net::SocketAddr,
        handle: Option<std::thread::JoinHandle<()>>,
    },
}

impl Drop for AppUnderTest {
    fn drop(&mut self) {
        match self {
            AppUnderTest::ExternalUrl => {}
            AppUnderTest::PreviewProcess { child } => {
                let _ = child.kill();
                let _ = child.wait();
            }
            AppUnderTest::StaticServer { stop, addr, handle } => {
                stop.store(true, Ordering::SeqCst);
                let _ = TcpStream::connect_timeout(addr, Duration::from_millis(100));
                if let Some(h) = handle.take() {
                    let _ = h.join();
                }
            }
        }
    }
}

/// Ensures the run's visual-verify artifacts directory is strictly outside the repo and worktree.
pub fn ensure_safe_artifacts_dir(
    workflows_dir: &Path,
    workflow_id: &str,
    repo_path: Option<&Path>,
    worktree_path: Option<&Path>,
) -> Result<PathBuf> {
    let dir = workflows_dir.join(artifacts_rel_dir(workflow_id));
    std::fs::create_dir_all(&dir)
        .map_err(|e| WorkflowError::internal(format!("creating visual artifacts dir: {e}")))?;
    let canon_dir = tamma_core::paths::canonicalize(&dir)
        .map_err(|e| WorkflowError::internal(format!("resolving visual artifacts dir: {e}")))?;
    for forbidden in [repo_path, worktree_path].into_iter().flatten() {
        if let Ok(canon_forbidden) = tamma_core::paths::canonicalize(forbidden) {
            if canon_dir == canon_forbidden || canon_dir.starts_with(&canon_forbidden) {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::Conflict,
                    "VISUAL_VERIFY.ARTIFACTS.INSIDE_REPO",
                    "visual verification artifacts must be written outside the project repository",
                ));
            }
        }
    }
    Ok(canon_dir)
}

impl Workflows {
    /// Absolute path on disk to a workflow run's visual-verification artifacts directory.
    pub fn visual_verify_artifacts_dir(&self, workflow_id: &str) -> PathBuf {
        self.cfg.dir.join(artifacts_rel_dir(workflow_id))
    }

    /// Evaluates one browser automation action through the shared [`DecisionModule`] and emits
    /// an abstract `DECISION.AUDIT.MADE` event into the workflow outbox.
    fn audit_browser_action(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        action_key: &str,
        stage_approved_by_user: bool,
    ) -> Result<()> {
        let policy = self.read(crate::policy::load_policy)?;
        let dial = policy.global_dial;
        let (entry, category, traits) =
            action_entry_from_catalog(shipped_catalog(), &policy, action_key, dial);
        let level = entry.level.unwrap_or(crate::governance::ALWAYS_HUMAN);
        let mut abstract_view = AbstractContext::new(action_key, category, level);
        abstract_view.traits = traits;
        abstract_view.counts = DecisionCounts {
            actions: 1,
            ..Default::default()
        };
        abstract_view.stage = Some(StageKind::classify(stage_id));

        let req = DecisionRequest {
            project_id: wf.project_id.clone(),
            run_id: wf.workflow_id.clone(),
            kind: DecisionKind::ToolApproval,
            action: ActionRef::from_entry(entry),
            concrete: LocalContext {
                subject_id: Some(stage_id.to_owned()),
                tool_name: Some(action_key.to_owned()),
                baseline_choice: Some(ChoiceId::allow_once()),
                baseline_reason: Some(DecisionReason::within_dial(dial)),
                ..Default::default()
            },
            abstract_view,
            choices: ChoiceSet::tool_approval(),
        };

        let (decision, audit) =
            DecisionModule::new(dial, Arc::new(RulesDecider), Arc::new(NoopAuditSink))
                .decide_with_audit(&req);
        self.tx(|tx| emit_decision_audit(tx, &audit))?;

        match decision.outcome {
            DecisionOutcome::Proceed => Ok(()),
            DecisionOutcome::Escalate if stage_approved_by_user => Ok(()),
            DecisionOutcome::Escalate => Err(WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                "GOVERNANCE.APPROVAL_REQUIRED",
                format!("browser action `{action_key}` requires approval"),
            )),
            DecisionOutcome::Refuse => Err(WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                "GOVERNANCE.DENIED",
                format!("project policy does not allow `{action_key}`"),
            )),
        }
    }

    /// Executes the `visual_verify` workflow stage using the `tamma-computer-use` browser broker
    /// headlessly.
    pub(crate) fn run_visual_verify(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        implement_stage: &str,
        plan_stage: &str,
        test_spec_stage: &str,
    ) -> Result<crate::engine::Step> {
        let mode = VisualVerifyMode::parse_value(&wf.params["visual_verify"]);
        if mode == VisualVerifyMode::Disabled {
            let skipped =
                VisualVerifyResult::skipped_result(&wf.workflow_id, "disabled_by_project_config");
            return self.finish_visual_verify(wf, stage_id, skipped);
        }

        let (plan, test_spec) = self.read(|c| {
            let get = |s: &str| -> Result<Option<Value>> {
                wf.accepted
                    .get(s)
                    .map(|id| crate::docs::require_document(c, id).map(|d| d.envelope.body))
                    .transpose()
            };
            Ok((
                get(plan_stage)?.unwrap_or(Value::Null),
                get(test_spec_stage)?,
            ))
        })?;

        let repo_path = wf.params["repo_path"].as_str().map(PathBuf::from);
        let worktree_path = wf
            .outputs
            .get(implement_stage)
            .and_then(|o| o["worktree_id"].as_str())
            .and_then(|id| {
                self.cfg
                    .ports
                    .workspace
                    .as_ref()
                    .and_then(|ws| ws.active_path(id).ok())
            });
        let inspect_root = worktree_path.as_deref().or(repo_path.as_deref());

        let preview_url = wf.params["preview_url"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                wf.params["visual_verify"]["url"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
            })
            .map(str::to_owned);
        let preview_command: Option<Vec<String>> =
            serde_json::from_value(wf.params["preview_command"].clone())
                .ok()
                .flatten()
                .filter(|v: &Vec<String>| !v.is_empty());

        let ui_detection = inspect_root.map(detect_project_ui).unwrap_or_default();
        let plan_requested =
            plan_requests_visual_verify(&plan, test_spec.as_ref(), wf.params["brief"].as_str());

        let should_run = match mode {
            VisualVerifyMode::Disabled => false,
            VisualVerifyMode::Enabled => true,
            VisualVerifyMode::Auto => {
                preview_url.is_some()
                    || preview_command.is_some()
                    || ui_detection.has_ui
                    || plan_requested
            }
        };

        if !should_run {
            let skipped = VisualVerifyResult::skipped_result(&wf.workflow_id, "no_ui_detected");
            return self.finish_visual_verify(wf, stage_id, skipped);
        }

        // Governance gate for the visual verify step (provisional browser automation level).
        if let Some(step) = self.action_gate(
            wf,
            stage_id,
            ACTION_VISUAL_VERIFY,
            "Check the app's screens in a headless browser?",
        )? {
            return Ok(step);
        }
        let stage_approved_by_user = self.read(|c| {
            let revision = format!("g{}", wf.generation);
            let bm_id = crate::tasks::bookmark_id(
                &wf.workflow_id,
                wf.generation,
                "action",
                stage_id,
                &revision,
                0,
            );
            Ok(crate::tasks::get_bookmark(c, &bm_id)?
                .and_then(|b| b.response)
                .is_some_and(|r| r["decision"] == "accept"))
        })?;

        let artifacts_dir = ensure_safe_artifacts_dir(
            &self.cfg.dir,
            &wf.workflow_id,
            repo_path.as_deref(),
            worktree_path.as_deref(),
        )?;

        let interactions = extract_interactions(&wf.params, &plan, test_spec.as_ref());

        // Start or locate the app under test.
        let (target_url, _app_guard) =
            match resolve_app_under_test(preview_url, preview_command, inspect_root) {
                Ok(pair) => pair,
                Err(reason) => {
                    let result = failed_setup_result(&wf.workflow_id, &reason);
                    return self.finish_visual_verify(wf, stage_id, result);
                }
            };

        // Obtain the headless browser broker (daemon's NativeRuntime, or a local headless runtime
        // rooted under workflows state dir, never inside the repo).
        let owned_runtime;
        let broker: &BrowserBroker = if let Some(rt) = self.cfg.ports.native.as_ref() {
            &rt.browser
        } else {
            let native_root = self.cfg.dir.join("native-headless");
            let cfg = tamma_computer_use::RuntimeConfig::new(native_root);
            owned_runtime = tamma_computer_use::NativeRuntime::open(
                cfg,
                tamma_computer_use::memory_sink().0,
            )
            .map_err(|e| WorkflowError::internal(format!("headless browser runtime: {e}")))?;
            &owned_runtime.browser
        };

        let result = self.execute_headless_checks(
            wf,
            stage_id,
            broker,
            &target_url,
            &interactions,
            &artifacts_dir,
            stage_approved_by_user,
        )?;
        self.finish_visual_verify(wf, stage_id, result)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_headless_checks(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        broker: &BrowserBroker,
        target_url: &str,
        interactions: &[VisualInteraction],
        artifacts_dir: &Path,
        stage_approved_by_user: bool,
    ) -> Result<VisualVerifyResult> {
        let mut governed_actions = vec![ACTION_VISUAL_VERIFY.to_owned()];

        // 1. Govern & open page headlessly.
        self.audit_browser_action(wf, stage_id, ACTION_BROWSER_OPEN, stage_approved_by_user)?;
        governed_actions.push(ACTION_BROWSER_OPEN.to_owned());

        let thread_id = format!("{}:{stage_id}", wf.workflow_id);
        let session = match broker.open_headless_session(&thread_id, Some(target_url.to_owned())) {
            Ok(s) => s,
            Err(e) => {
                return Ok(failed_setup_result(
                    &wf.workflow_id,
                    &format!("headless browser session failed: {e}"),
                ));
            }
        };
        struct SessionGuard<'a> {
            broker: &'a BrowserBroker,
            thread_id: String,
            session_id: String,
        }
        impl Drop for SessionGuard<'_> {
            fn drop(&mut self) {
                let _ = self.broker.close_session(&self.thread_id, &self.session_id);
            }
        }
        let _session_guard = SessionGuard {
            broker,
            thread_id: thread_id.clone(),
            session_id: session.session_id.clone(),
        };

        let mut screenshots = Vec::new();
        let mut findings = Vec::new();

        // 2. Capture initial screenshot.
        self.audit_browser_action(
            wf,
            stage_id,
            ACTION_BROWSER_SCREENSHOT,
            stage_approved_by_user,
        )?;
        governed_actions.push(ACTION_BROWSER_SCREENSHOT.to_owned());
        if let Ok(shot) = capture_and_save(
            broker,
            &thread_id,
            &session.session_id,
            artifacts_dir,
            &wf.workflow_id,
            1,
            "initial",
        ) {
            screenshots.push(shot);
        }

        // 3. Initial DOM/layout/links/images/contrast audit + console errors.
        let initial_audit = broker
            .visual_audit(&thread_id, &session.session_id)
            .map_err(|e| WorkflowError::internal(format!("visual audit failed: {e}")))?;
        let mut layout_issues = initial_audit.layout_issues.len();
        let mut broken_images = initial_audit.broken_images.len();
        let mut broken_links = initial_audit.broken_links.len();
        let mut contrast_issues = initial_audit.contrast_issues.len();
        let mut contrast_measured = initial_audit.contrast_measured_count;
        collect_audit_findings(&initial_audit, "initial", &mut findings);

        let mut seen_console_errors = 0usize;
        let mut console_errors = collect_console_errors(
            broker,
            &thread_id,
            &session.session_id,
            "initial",
            &mut seen_console_errors,
            &mut findings,
        );

        // 4. Execute basic interactions named in the plan / acceptance criteria.
        let mut interaction_failures = 0usize;
        let mut interactions_executed = 0usize;
        let mut shot_index = 2usize;

        for (idx, step) in interactions.iter().enumerate() {
            let action_key = match step.kind {
                InteractionKind::Click => ACTION_BROWSER_CLICK,
                InteractionKind::Type => ACTION_BROWSER_TYPE,
                InteractionKind::Navigate => ACTION_BROWSER_OPEN,
            };
            self.audit_browser_action(wf, stage_id, action_key, stage_approved_by_user)?;
            if !governed_actions.iter().any(|k| k == action_key) {
                governed_actions.push(action_key.to_owned());
            }
            interactions_executed += 1;

            let state_name = step
                .label
                .as_deref()
                .map(sanitize_state_name)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "{}-{}",
                        match step.kind {
                            InteractionKind::Click => "click",
                            InteractionKind::Type => "type",
                            InteractionKind::Navigate => "navigate",
                        },
                        idx + 1
                    )
                });

            let step_res =
                match step.kind {
                    InteractionKind::Navigate => {
                        let nav_url = resolve_interaction_url(target_url, &step.target);
                        seen_console_errors = 0;
                        broker
                            .navigate(&thread_id, &session.session_id, &nav_url)
                            .map(|_| ())
                    }
                    InteractionKind::Click => broker
                        .snapshot(&thread_id, &session.session_id)
                        .and_then(|snap| match find_node_ref(&snap, &step.target, false) {
                            Some(r) => broker
                                .click(&thread_id, &session.session_id, &r)
                                .map(|_| ()),
                            None => Err(tamma_computer_use::CuError::not_found(format!(
                                "no element matching {:?}",
                                step.target
                            ))),
                        }),
                    InteractionKind::Type => broker
                        .snapshot(&thread_id, &session.session_id)
                        .and_then(|snap| match find_node_ref(&snap, &step.target, true) {
                            Some(r) => broker
                                .type_text(
                                    &thread_id,
                                    &session.session_id,
                                    &r,
                                    step.value.as_deref().unwrap_or_default(),
                                )
                                .map(|_| ()),
                            None => Err(tamma_computer_use::CuError::not_found(format!(
                                "no input matching {:?}",
                                step.target
                            ))),
                        }),
                };

            if let Err(err) = step_res {
                interaction_failures += 1;
                push_finding(
                    &mut findings,
                    "interactions",
                    "error",
                    format!("{state_name}: {}", scrub_text(&err.message)),
                );
            } else if let Some(expected) = step.expect_text.as_deref().filter(|s| !s.is_empty()) {
                let text = broker
                    .evaluate_headless_json(
                        &thread_id,
                        &session.session_id,
                        "document.body ? (document.body.innerText || '') : ''",
                    )
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                if !text.contains(expected) {
                    interaction_failures += 1;
                    push_finding(
                        &mut findings,
                        "interactions",
                        "error",
                        format!(
                            "{state_name}: expected text {:?} not found after interaction",
                            expected.chars().take(64).collect::<String>()
                        ),
                    );
                }
            }

            // Capture screenshot at this key state and re-audit.
            self.audit_browser_action(
                wf,
                stage_id,
                ACTION_BROWSER_SCREENSHOT,
                stage_approved_by_user,
            )?;
            if let Ok(shot) = capture_and_save(
                broker,
                &thread_id,
                &session.session_id,
                artifacts_dir,
                &wf.workflow_id,
                shot_index,
                &state_name,
            ) {
                screenshots.push(shot);
                shot_index += 1;
            }
            if let Ok(audit) = broker.visual_audit(&thread_id, &session.session_id) {
                layout_issues += audit.layout_issues.len();
                broken_images += audit.broken_images.len();
                broken_links += audit.broken_links.len();
                contrast_issues += audit.contrast_issues.len();
                contrast_measured = contrast_measured.max(audit.contrast_measured_count);
                collect_audit_findings(&audit, &state_name, &mut findings);
            }
            console_errors += collect_console_errors(
                broker,
                &thread_id,
                &session.session_id,
                &state_name,
                &mut seen_console_errors,
                &mut findings,
            );
        }

        let checks = VisualChecks {
            layout: CheckStatus {
                passed: layout_issues == 0,
                issue_count: layout_issues,
                measured_count: None,
                executed_count: None,
            },
            console_errors: CheckStatus {
                passed: console_errors == 0,
                issue_count: console_errors,
                measured_count: None,
                executed_count: None,
            },
            broken_links: CheckStatus {
                passed: broken_links == 0,
                issue_count: broken_links,
                measured_count: None,
                executed_count: None,
            },
            broken_images: CheckStatus {
                passed: broken_images == 0,
                issue_count: broken_images,
                measured_count: None,
                executed_count: None,
            },
            interactions: CheckStatus {
                passed: interaction_failures == 0,
                issue_count: interaction_failures,
                measured_count: None,
                executed_count: Some(interactions_executed),
            },
            contrast: CheckStatus {
                passed: contrast_issues == 0,
                issue_count: contrast_issues,
                measured_count: Some(contrast_measured),
                executed_count: None,
            },
        };
        let passed = checks.all_passed();

        Ok(VisualVerifyResult {
            passed,
            skipped: false,
            skip_reason: None,
            blocks_completion: !passed,
            role: VISUAL_VERIFY_ROLE.to_owned(),
            backend: session.backend.as_str().to_owned(),
            headless: session.capabilities.headless && session.backend.is_headless(),
            url: Some(strip_url_credentials(target_url)),
            checks,
            findings,
            screenshots,
            artifacts_dir_rel: artifacts_rel_dir(&wf.workflow_id),
            governed_actions,
        })
    }

    fn finish_visual_verify(
        &self,
        wf: &WorkflowRow,
        stage_id: &str,
        result: VisualVerifyResult,
    ) -> Result<crate::engine::Step> {
        let output = serde_json::to_value(&result)?;
        self.tx(|tx| {
            crate::events::ev(
                EVENT_VISUAL_VERIFY_COMPLETED,
                json!({
                    "workflow_id": wf.workflow_id,
                    "project_id": wf.project_id,
                    "issue_id": wf.issue_id,
                    "stage_id": stage_id,
                    "role": result.role,
                    "status": result.event_status(),
                    "passed": result.passed,
                    "skipped": result.skipped,
                    "skip_reason": result.skip_reason,
                    "blocks_completion": result.blocks_completion,
                    "headless": result.headless,
                    "backend": result.backend,
                    "checks": result.checks,
                    "finding_count": result.findings.len(),
                    "findings": result.findings,
                    "screenshot_count": result.screenshots.len(),
                    "screenshots": result.screenshots,
                    "artifacts_dir_rel": result.artifacts_dir_rel,
                    "governed_actions": result.governed_actions,
                }),
            )
            .tag("workflowId", &wf.workflow_id)
            .tag("issueId", &wf.issue_id)
            .tag("projectId", &wf.project_id)
            .emit(tx)
        })?;

        Ok(crate::engine::Step::Done {
            capture: None,
            document_id: None,
            output: Some(output),
        })
    }
}

fn failed_setup_result(workflow_id: &str, reason: &str) -> VisualVerifyResult {
    let mut checks = VisualChecks::skipped();
    checks.interactions.passed = false;
    checks.interactions.issue_count = 1;
    VisualVerifyResult {
        passed: false,
        skipped: false,
        skip_reason: None,
        blocks_completion: true,
        role: VISUAL_VERIFY_ROLE.to_owned(),
        backend: BackendKind::HeadlessChromium.as_str().to_owned(),
        headless: true,
        url: None,
        checks,
        findings: vec![VisualFinding {
            check: "setup".to_owned(),
            severity: "error".to_owned(),
            message: scrub_text(reason),
        }],
        screenshots: Vec::new(),
        artifacts_dir_rel: artifacts_rel_dir(workflow_id),
        governed_actions: vec![ACTION_VISUAL_VERIFY.to_owned()],
    }
}

fn push_finding(out: &mut Vec<VisualFinding>, check: &str, severity: &str, message: String) {
    if out.len() >= MAX_FINDINGS {
        return;
    }
    let clean = scrub_text(&message);
    if !out.iter().any(|f| f.check == check && f.message == clean) {
        out.push(VisualFinding {
            check: check.to_owned(),
            severity: severity.to_owned(),
            message: clean,
        });
    }
}

fn collect_audit_findings(audit: &PageVisualAudit, state: &str, out: &mut Vec<VisualFinding>) {
    for issue in &audit.layout_issues {
        push_finding(
            out,
            "layout",
            "error",
            format!(
                "[{state}] {} ({}): {}",
                issue.kind, issue.selector, issue.detail
            ),
        );
    }
    for img in &audit.broken_images {
        push_finding(
            out,
            "broken_images",
            "error",
            format!(
                "[{state}] {} ({}): {}",
                img.selector,
                strip_url_credentials(&img.src),
                img.reason
            ),
        );
    }
    for link in &audit.broken_links {
        push_finding(
            out,
            "broken_links",
            "error",
            format!(
                "[{state}] {} ({}): {}",
                link.selector,
                strip_url_credentials(&link.href),
                link.reason
            ),
        );
    }
    for c in &audit.contrast_issues {
        push_finding(
            out,
            "contrast",
            "error",
            format!(
                "[{state}] {}: contrast {:.2}:1 < {:.1}:1 ({} on {})",
                c.selector, c.ratio, c.required, c.foreground, c.background
            ),
        );
    }
}

fn collect_console_errors(
    broker: &BrowserBroker,
    thread_id: &str,
    session_id: &str,
    state: &str,
    seen: &mut usize,
    out: &mut Vec<VisualFinding>,
) -> usize {
    let entries = broker
        .console(
            thread_id,
            session_id,
            tamma_computer_use::browser::broker::ConsoleFilter {
                level: Some("error".to_owned()),
                contains: None,
                limit: Some(50),
            },
        )
        .ok()
        .and_then(|v| v["entries"].as_array().cloned())
        .unwrap_or_default();
    let start = (*seen).min(entries.len());
    let new_entries = &entries[start..];
    *seen = entries.len();
    for e in new_entries {
        if let Some(text) = e["text"].as_str() {
            push_finding(
                out,
                "console_errors",
                "error",
                format!("[{state}] console error: {text}"),
            );
        }
    }
    new_entries.len()
}

fn capture_and_save(
    broker: &BrowserBroker,
    thread_id: &str,
    session_id: &str,
    artifacts_dir: &Path,
    workflow_id: &str,
    index: usize,
    state: &str,
) -> std::result::Result<ScreenshotArtifact, tamma_computer_use::CuError> {
    let shot = broker.capture_screenshot(thread_id, session_id)?;
    let slug = sanitize_state_name(state);
    let filename = format!("{index:02}-{slug}.png");
    let full_path = artifacts_dir.join(&filename);
    std::fs::write(&full_path, &shot.png_bytes).map_err(|e| {
        tamma_computer_use::CuError::internal(format!("writing screenshot artifact: {e}"))
    })?;
    Ok(ScreenshotArtifact {
        state: state.to_owned(),
        artifact_rel_path: format!("{}/{filename}", artifacts_rel_dir(workflow_id)),
        filename,
        width: shot.info.width,
        height: shot.info.height,
        bytes: shot.info.bytes,
        sha256: shot.info.digest,
    })
}

fn sanitize_state_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "state".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn find_node_ref(snapshot: &Value, target: &str, prefer_input: bool) -> Option<String> {
    let nodes = snapshot["nodes"].as_array()?;
    let needle = target.trim().to_ascii_lowercase();
    let score = |n: &Value| -> Option<u8> {
        let name = n["name"].as_str().unwrap_or_default().to_ascii_lowercase();
        let role = n["role"].as_str().unwrap_or_default().to_ascii_lowercase();
        let is_input = matches!(role.as_str(), "textbox" | "combobox" | "searchbox");
        let role_bonus = u8::from(prefer_input == is_input);
        if name == needle {
            Some(4 + role_bonus)
        } else if name.contains(&needle) || needle.contains(&name) && !name.is_empty() {
            Some(2 + role_bonus)
        } else if role == needle {
            Some(1 + role_bonus)
        } else {
            None
        }
    };
    nodes
        .iter()
        .filter_map(|n| {
            let s = score(n)?;
            let r = n["ref"].as_str()?;
            Some((s, r.to_owned()))
        })
        .max_by_key(|(s, _)| *s)
        .map(|(_, r)| r)
}

fn resolve_interaction_url(base_url: &str, target: &str) -> String {
    let trimmed = target.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_owned();
    }
    let origin = tamma_computer_use::browser::backend::origin_of(base_url);
    if origin == "null" {
        return trimmed.to_owned();
    }
    if trimmed.starts_with('/') {
        format!("{origin}{trimmed}")
    } else {
        format!("{origin}/{trimmed}")
    }
}

fn resolve_app_under_test(
    preview_url: Option<String>,
    preview_command: Option<Vec<String>>,
    inspect_root: Option<&Path>,
) -> std::result::Result<(String, AppUnderTest), String> {
    if let Some(cmd) = preview_command {
        let cwd = inspect_root
            .ok_or_else(|| "preview_command configured without a project directory".to_owned())?;
        return start_preview_command(cwd, &cmd, preview_url);
    }
    if let Some(url) = preview_url {
        return Ok((url, AppUnderTest::ExternalUrl));
    }
    if let Some(root) = inspect_root {
        for candidate in [
            root.to_path_buf(),
            root.join("dist"),
            root.join("build"),
            root.join("public"),
        ] {
            if candidate.join("index.html").is_file() {
                return start_static_server(candidate);
            }
        }
    }
    Err(
        "UI detected, but no preview_url, preview_command, or static index.html is configured"
            .to_owned(),
    )
}

fn start_preview_command(
    cwd: &Path,
    argv: &[String],
    expected_url: Option<String>,
) -> std::result::Result<(String, AppUnderTest), String> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| "preview_command is empty".to_owned())?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(tamma_core::paths::simplified(cwd))
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "SystemRoot",
        "ComSpec",
        "PATHEXT",
        "TEMP",
        "TMP",
        "TMPDIR",
        "NODE_ENV",
    ] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.env(tamma_core::AGENT_SESSION_ENV, "1");
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start preview_command: {e}"))?;

    let (tx, rx) = std::sync::mpsc::channel::<String>();
    if let Some(stdout) = child.stdout.take() {
        let tx_out = tx.clone();
        std::thread::spawn(move || scan_stream_for_url(stdout, tx_out));
    }
    if let Some(stderr) = child.stderr.take() {
        std::thread::spawn(move || scan_stream_for_url(stderr, tx));
    }

    let deadline = Instant::now() + PREVIEW_START_TIMEOUT;
    let url = loop {
        if let Some(u) = expected_url.as_ref() {
            if probe_loopback_ready(u) {
                break u.clone();
            }
        }
        if let Ok(found) = rx.recv_timeout(Duration::from_millis(100)) {
            let target = expected_url.clone().unwrap_or(found);
            if probe_loopback_ready(&target) {
                break target;
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("preview_command exited early ({status})"));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("timed out waiting for preview_command to serve a local URL".to_owned());
        }
    };
    Ok((url, AppUnderTest::PreviewProcess { child }))
}

fn scan_stream_for_url(stream: impl Read, tx: std::sync::mpsc::Sender<String>) {
    static URL_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"https?://(?:127\.0\.0\.1|localhost|\[::1\]):\d+(?:/[^\s]*)?")
            .expect("loopback url regex compiles")
    });
    let reader = BufReader::new(stream);
    for line in reader.lines().map_while(std::result::Result::ok) {
        if let Some(m) = URL_RE.find(&line) {
            let _ = tx.send(m.as_str().trim_end_matches(['.', ',', ')']).to_owned());
        }
    }
}

fn probe_loopback_ready(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let Ok(mut addrs) = std::net::ToSocketAddrs::to_socket_addrs(authority) else {
        return false;
    };
    let Some(addr) = addrs.find(|a| a.ip().is_loopback()) else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

fn start_static_server(root: PathBuf) -> std::result::Result<(String, AppUnderTest), String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("failed to bind static preview server: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("static preview local_addr: {e}"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            serve_static_request(stream, &root);
        }
    });
    Ok((
        format!("http://127.0.0.1:{}/", addr.port()),
        AppUnderTest::StaticServer {
            stop,
            addr,
            handle: Some(handle),
        },
    ))
}

fn serve_static_request(mut stream: TcpStream, root: &Path) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 4096];
    let Ok(n) = stream.read(&mut buf) else {
        return;
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let mut parts = req.lines().next().unwrap_or_default().split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let raw_path = parts.next().unwrap_or("/");
    let clean_path = raw_path.split(['?', '#']).next().unwrap_or("/");
    let rel = clean_path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    let Some(file_path) = crate::ports::contained(root, rel) else {
        let _ = stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    let target = if file_path.is_dir() {
        file_path.join("index.html")
    } else {
        file_path
    };
    match std::fs::read(&target) {
        Ok(bytes) => {
            let ct = match target.extension().and_then(|e| e.to_str()) {
                Some("html") => "text/html; charset=utf-8",
                Some("css") => "text/css; charset=utf-8",
                Some("js" | "mjs") => "application/javascript; charset=utf-8",
                Some("json") => "application/json",
                Some("svg") => "image/svg+xml",
                Some("png") => "image/png",
                Some("jpg" | "jpeg") => "image/jpeg",
                _ => "application/octet-stream",
            };
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            if method != "HEAD" {
                let _ = stream.write_all(&bytes);
            }
        }
        Err(_) if rel == "favicon.ico" => {
            let _ = stream.write_all(
                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
        Err(_) => {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_web_and_desktop_frontends_and_skips_backend_only_repos() {
        let backend = tempfile::tempdir().unwrap();
        std::fs::write(
            backend.path().join("Cargo.toml"),
            "[package]\nname = \"api\"\n",
        )
        .unwrap();
        assert!(!detect_project_ui(backend.path()).has_ui);

        let web = tempfile::tempdir().unwrap();
        std::fs::write(
            web.path().join("package.json"),
            r#"{"dependencies":{"react":"^19.0.0"}}"#,
        )
        .unwrap();
        let d = detect_project_ui(web.path());
        assert!(d.has_ui, "{d:?}");

        let desktop = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(desktop.path().join("apps/desktop/src-tauri")).unwrap();
        std::fs::write(
            desktop
                .path()
                .join("apps/desktop/src-tauri/tauri.conf.json"),
            "{}",
        )
        .unwrap();
        assert!(detect_project_ui(desktop.path()).has_ui);
    }

    #[test]
    fn extracts_declarative_interactions_from_plan_and_test_spec() {
        let plan = json!({
            "summary": "Verify UI form flow with visual check",
            "tasks": [{
                "id": "T1",
                "title": "Submit form",
                "description": "Type \"Ada\" into \"Name\" and click \"Save\" then navigate \"/done\""
            }]
        });
        assert!(plan_requests_visual_verify(&plan, None, None));
        let steps = extract_interactions(&json!({}), &plan, None);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].kind, InteractionKind::Type);
        assert_eq!(steps[0].target, "Name");
        assert_eq!(steps[0].value.as_deref(), Some("Ada"));
        assert_eq!(steps[1].kind, InteractionKind::Click);
        assert_eq!(steps[1].target, "Save");
        assert_eq!(steps[2].kind, InteractionKind::Navigate);
        assert_eq!(steps[2].target, "/done");
    }

    #[test]
    fn refuses_artifacts_dir_inside_repo() {
        let repo = tempfile::tempdir().unwrap();
        let err =
            ensure_safe_artifacts_dir(repo.path(), "wf-1", Some(repo.path()), None).unwrap_err();
        assert_eq!(
            err.stable_code(),
            Some("VISUAL_VERIFY.ARTIFACTS.INSIDE_REPO")
        );
    }
}
