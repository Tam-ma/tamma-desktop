//! D9-3: the `config.*` RPC surface over the four-layer catalog.
//!
//! * `config.resolve` / `config.layers` / `config.provenance` expose the merged document, each
//!   layer's sources and the winning layer for every leaf.
//! * `config.validate` checks a TOML or JSON candidate (line numbers for TOML) without saving.
//! * `config.set_local` / `config.reset_section` write layer four — `<repo>/.tamma/local.toml`
//!   (`scope: local`, atomic temp + rename) or daemon runtime overrides (`scope: runtime`).
//!   The full candidate validates first; a failed change keeps the last valid generation and
//!   emits `CONFIG.VALIDATION.FAILED`. `expected_generation` fences concurrent editors.
//! * Governance is re-resolved at every admission (live floors).
//!
//! Events never carry local paths: a project is identified by a short hash (`projectKey`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::{self, Diagnostic, Inputs, Layer, Resolved};
use crate::error::{codes, Result, ThreadsError};
use crate::events::{ev, Ev};
use crate::service::{canonical_dir, parse, path_label, Threads};
use crate::tree::now;
use tamma_workflows::test_command::{CommandAnswer, LintAnswer};

/// The config scope key for a repository (`global` without one).
pub(crate) fn project_key(repo: Option<&Path>) -> String {
    repo.map_or_else(|| "global".to_owned(), |p| p.to_string_lossy().into_owned())
}

fn key_label(key: &str) -> String {
    if key == "global" {
        "global".into()
    } else {
        path_label(Path::new(key))
    }
}

/// The value a dot path takes in runtime overrides. A row may set the path itself or a
/// containing table (`project`); later (more specific) rows win, as in the merge.
pub(crate) fn runtime_value<'a>(runtime: &'a [(String, Value)], path: &str) -> Option<&'a Value> {
    runtime
        .iter()
        .filter_map(|(p, v)| {
            if p == path {
                Some(v)
            } else {
                let rest = path.strip_prefix(p.as_str())?.strip_prefix('.')?;
                config::get_path(v, rest)
            }
        })
        .next_back()
}

/// Runtime overrides for a project (dot path → value).
pub(crate) fn runtime_overrides(c: &Connection, key: &str) -> Result<Vec<(String, Value)>> {
    let own = own_overrides(c, key)?;
    let mut overrides = own.clone();
    if key != "global" {
        // The desktop messaging switches apply to every project on this machine...
        overrides.extend(own_overrides(c, "global")?.into_iter().filter(|(path, _)| {
            path == "agents" || path == "agents.messaging" || path.starts_with("agents.messaging.")
        }));
        // ...but for one whose own setting the person chose.
        for path in ["agents.messaging.enabled", "agents.messaging.cross_project"] {
            if let Some(chosen) = runtime_value(&own, path) {
                overrides.push((path.to_owned(), chosen.clone()));
            }
        }
    }
    Ok(overrides)
}

/// The runtime overrides set for `key` itself, without the machine-wide messaging switches.
pub(crate) fn own_overrides(c: &Connection, key: &str) -> Result<Vec<(String, Value)>> {
    let mut stmt = c.prepare_cached(
        "SELECT path, value FROM config_runtime WHERE project_key = ?1 ORDER BY path",
    )?;
    let rows = stmt
        .query_map([key], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(p, v)| serde_json::from_str(&v).ok().map(|v| (p, v)))
        .collect())
}

fn generation(c: &Connection, key: &str) -> Result<i64> {
    Ok(c.query_row(
        "SELECT generation FROM config_snapshots WHERE project_key = ?1",
        [key],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or(0))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeParams {
    #[serde(default)]
    repo_path: Option<String>,
    #[serde(default)]
    section: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidateParams {
    #[serde(default)]
    repo_path: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetParams {
    #[serde(default)]
    repo_path: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    path: String,
    value: Value,
    #[serde(default)]
    expected_generation: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetParams {
    #[serde(default)]
    repo_path: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    section: String,
    #[serde(default)]
    expected_generation: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProvenanceParams {
    #[serde(default)]
    repo_path: Option<String>,
    path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MountsParams {
    #[serde(default)]
    repo_path: Option<String>,
    #[serde(default)]
    role: Option<String>,
}

pub(crate) fn repo_of(raw: Option<&String>) -> Result<Option<PathBuf>> {
    raw.map(|r| canonical_dir(r, "repo_path")).transpose()
}

fn layers_view(r: &Resolved) -> Vec<Value> {
    r.layers
        .iter()
        .map(|l| {
            json!({
                "layer": l.layer.wire(),
                "sources": l.sources,
                "sections": l.doc.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
                "diagnostics": l.diagnostics,
            })
        })
        .collect()
}

/// New errors a candidate introduces relative to the active config.
fn introduced<'a>(before: &Resolved, after: &'a Resolved) -> Vec<&'a Diagnostic> {
    let old: BTreeSet<(&str, &str)> = before
        .errors()
        .iter()
        .map(|d| (d.code, d.path.as_str()))
        .collect();
    after
        .errors()
        .into_iter()
        .filter(|d| !old.contains(&(d.code, d.path.as_str())))
        .collect()
}

fn rejection_code(errors: &[&Diagnostic]) -> &'static str {
    if errors.iter().any(|d| d.code == codes::CONFIG_SECRET) {
        codes::CONFIG_SECRET
    } else if errors.iter().any(|d| d.code == codes::CONFIG_FLOOR) {
        codes::CONFIG_FLOOR
    } else if errors.iter().any(|d| d.code == codes::CI_DISPATCH) {
        codes::CI_DISPATCH
    } else {
        codes::CONFIG_INVALID
    }
}

fn valid_path(path: &str) -> Result<()> {
    let parts = config::split_path(path);
    if parts.is_empty()
        || path.len() > 256
        || parts
            .iter()
            .any(|p| p.is_empty() || p.chars().any(char::is_control))
        || !config::SECTIONS.contains(&parts[0])
    {
        return Err(ThreadsError::invalid(format!(
            "path must start with a config section ({})",
            config::SECTIONS.join(", ")
        )));
    }
    Ok(())
}

fn is_active_decision_key(key: &str) -> bool {
    tamma_decide::SETTINGS_KEYS.contains(&key) || tamma_decide::POINT_IDS.contains(&key)
}

/// `decisions.consent_version` is stamped by the daemon when consent is given, never written
/// by a client: stamping it onto an older consent would skip giving consent again.
const CONSENT_VERSION_KEY: &str = "consent_version";

fn is_stale_decision_runtime_path(path: &str) -> bool {
    let parts = config::split_path(path);
    parts.first().copied() == Some("decisions")
        && parts.get(1).is_some_and(|k| !is_active_decision_key(k))
}

fn validate_decisions_write(path: &str, value: &Value) -> Result<()> {
    let parts = config::split_path(path);
    if parts.first().copied() != Some("decisions") {
        return Ok(());
    }
    match parts.get(1).copied() {
        Some(CONSENT_VERSION_KEY) => Err(ThreadsError::invalid_coded(
            codes::CONFIG_INVALID,
            "decisions.consent_version is set when consent is given",
        )),
        Some(key) if !is_active_decision_key(key) => Err(ThreadsError::invalid_coded(
            codes::CONFIG_INVALID,
            format!(
                "decision key `{key}` is not active; expected consent, act_enabled, or one of {}",
                tamma_decide::POINT_IDS.join(", ")
            ),
        )),
        None => {
            if let Some(obj) = value.as_object() {
                if let Some(bad) = obj.keys().find(|k| !is_active_decision_key(k)) {
                    return Err(ThreadsError::invalid_coded(
                        codes::CONFIG_INVALID,
                        format!(
                            "decision key `{bad}` is not active; expected consent, act_enabled, or one of {}",
                            tamma_decide::POINT_IDS.join(", ")
                        ),
                    ));
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Atomic write of `local.toml` (temp file + rename, `0600`).
fn write_local(repo: &Path, doc: &Value) -> Result<()> {
    let dir = config::local_dir(repo);
    let path = config::local_path(repo);
    std::fs::create_dir_all(&dir)?;
    let body = config::to_toml(doc).map_err(|e| {
        ThreadsError::invalid(format!("local config cannot be written as TOML: {e}"))
    })?;
    let tmp = dir.join(format!(".local.toml.{}.tmp", uuid::Uuid::now_v7()));
    std::fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// A layer-four edit: `Some(value)` sets, `None` removes.
/// See [`Threads::apply_hooked`]: the resolved config after a change and its runtime rows.
pub(crate) type ApplyHook<'a> = &'a dyn Fn(&Resolved, &[(String, Value)]) -> Result<Vec<Ev>>;

pub(crate) struct Edit {
    pub(crate) path: String,
    pub(crate) value: Option<Value>,
}

/// Where a project stands on its lint command, from Tamma's own runtime config.
struct LintState {
    /// The person's `project.lint_command`.
    confirmed: Option<Vec<String>>,
    /// The digest of what it runs now.
    current: Option<String>,
    /// It runs what it ran when the person confirmed it.
    unchanged: bool,
    /// What the card offers while it is not confirmed (or changed): the earlier answer, then
    /// the commands the project's files configure.
    offer: Vec<Vec<String>>,
}

fn lint_state(repo: &Path, runtime: &[(String, Value)]) -> LintState {
    let confirmed = runtime_value(runtime, "project.lint_command")
        .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
        .filter(|argv| !argv.is_empty());
    let current = confirmed
        .as_ref()
        .map(|argv| config::commands::definition_fingerprint(repo, argv));
    let unchanged = current.is_some()
        && runtime_value(runtime, "project.lint_command_fingerprint").and_then(Value::as_str)
            == current.as_deref();
    let mut offer: Vec<Vec<String>> = confirmed.iter().cloned().collect();
    for c in config::commands::lint_candidates(repo) {
        if !offer.contains(&c) {
            offer.push(c);
        }
    }
    LintState {
        confirmed,
        current,
        unchanged,
        offer,
    }
}

impl Threads {
    pub(crate) fn inputs(&self, repo: Option<&Path>) -> Result<Inputs> {
        let key = project_key(repo);
        Ok(Inputs {
            global_dir: self.cfg.global_dir.clone(),
            repo_root: repo.map(Path::to_path_buf),
            local_candidate: None,
            runtime: self.read(|c| runtime_overrides(c, &key))?,
        })
    }

    /// Whether `role` (an id or an alias such as `ux_designer`) may use the role-scoped tool
    /// `tool`: the role's `allowed_tools` lists it and its `denied_tools` does not. Read only
    /// from Tamma's built-in roles and the person's own configuration, never from a
    /// repository's files, so a cloned project cannot hand a tool to its own roles. Anything
    /// unreadable or unknown is a no.
    pub fn role_allows_tool(&self, role: &str, tool: &str) -> bool {
        let Ok(inputs) = self.inputs(None) else {
            return false;
        };
        let config = config::resolve(&inputs);
        if config.has_errors() {
            return false;
        }
        let Some(role) = config.role(role) else {
            return false;
        };
        let lists = |key: &str| {
            role[key]
                .as_array()
                .is_some_and(|list| list.iter().any(|t| t.as_str() == Some(tool)))
        };
        lists("allowed_tools") && !lists("denied_tools")
    }

    /// Daemon-wide opt-in. Project files cannot consent on the user's behalf.
    /// `context_mode` is read only from Tamma-owned runtime config, never from a file a
    /// repository or folder could carry; anything else there means the default (`full`).
    pub fn decision_settings(&self) -> Option<tamma_decide::DecisionSettings> {
        let inputs = self.inputs(None).ok()?;
        let config = config::resolve(&inputs);
        if config.has_errors() {
            return None;
        }
        let mut settings: tamma_decide::DecisionSettings =
            serde_json::from_value(config.value["decisions"].clone()).ok()?;
        settings.context_mode = runtime_value(&inputs.runtime, "decisions.context_mode")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        Some(settings)
    }

    pub fn workflow_project_config(&self, repo: &Path) -> Result<Value> {
        let inputs = self.inputs(Some(repo))?;
        let resolved = config::resolve(&inputs);
        let mut project = resolved.value["project"].clone();
        // Jev reasoning sends model-written text to a paid service, so only Tamma-owned runtime
        // config can switch it on, never a file a cloned repository commits; fails closed.
        project["jev_reasoning"] = json!(
            !resolved.has_errors()
                && runtime_value(&inputs.runtime, "project.jev_reasoning") == Some(&json!(true))
        );
        // The lint command counts only while what it runs is what it ran when the person
        // confirmed it (as the test command's card checks): every reader of this list (a run's
        // start, its read policy, the Orchestrator's checks) then never runs a changed script.
        let lint = lint_state(repo, &inputs.runtime);
        project["confirmed_commands"] = json!(inputs
            .runtime
            .iter()
            .filter(|(key, _)| match key.as_str() {
                "project.lint_command" => lint.unchanged,
                "project.test_command" | "project.build_command" | "project.preview_command" => {
                    true
                }
                _ => false,
            })
            .map(|(_, value)| value)
            .collect::<Vec<_>>());
        // The person's answer to "which command checks work here?", from Tamma-owned runtime
        // config only (never a file the repository commits): the confirmed command with the
        // digest of what it ran when confirmed and of what it runs now, or a decline. The
        // candidates are suggestions read from the project's manifests.
        let confirmed = runtime_value(&inputs.runtime, "project.test_command")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
            .filter(|argv| !argv.is_empty());
        project["test_command_confirmed"] = json!(confirmed);
        project["test_command_fingerprint"] = json!(confirmed.as_ref().and_then(|_| {
            runtime_value(&inputs.runtime, "project.test_command_fingerprint")
                .and_then(Value::as_str)
                .filter(|f| !f.is_empty())
        }));
        project["test_command_current_fingerprint"] = json!(confirmed
            .as_ref()
            .map(|argv| config::commands::definition_fingerprint(repo, argv)));
        project["test_command_declined"] = json!(
            runtime_value(&inputs.runtime, "project.test_command_declined") == Some(&json!(true))
        );
        project["test_candidates"] = json!(config::commands::test_candidates(repo));
        // The lint command the person confirmed, bound to what it runs like the test command,
        // and what the card offers while there is none: an earlier answer whose definition
        // changed, then the commands the project's files configure. A "no" stands while every
        // command offered is one the person said no to (the commands only, never the files
        // that define them: a "no" gives no trust, so an unrelated edit never asks again).
        project["lint_command_confirmed"] = json!(lint.confirmed);
        project["lint_command_fingerprint"] = json!(lint.confirmed.as_ref().and_then(|_| {
            runtime_value(&inputs.runtime, "project.lint_command_fingerprint")
                .and_then(Value::as_str)
                .filter(|f| !f.is_empty())
        }));
        project["lint_command_current_fingerprint"] = json!(lint.current);
        let declined: Vec<Vec<String>> =
            runtime_value(&inputs.runtime, "project.lint_command_declined")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
        project["lint_command_declined"] =
            json!(!lint.offer.is_empty() && lint.offer.iter().all(|c| declined.contains(c)));
        project["lint_candidates"] = json!(lint.offer);
        Ok(project)
    }

    /// Records the person's answer to the test command card for the project at `repo`, in
    /// Tamma's own runtime config (the store a confirmed command is read from). The test
    /// command: confirmed (with the digest of what it runs now), declined, or not asked (a
    /// lint-only card). The lint command: confirmed as `project.lint_command` (its digest is
    /// kept with it, see [`Self::apply_hooked`]), declined (the digest of the offer the person
    /// said no to), or left as it is.
    pub fn set_project_test_command(
        &self,
        repo: &Path,
        test: CommandAnswer<'_>,
        lint: LintAnswer<'_>,
    ) -> Result<()> {
        let mut edits = match test {
            CommandAnswer::Confirmed(argv) => vec![
                Edit {
                    path: "project.test_command".into(),
                    value: Some(json!(argv)),
                },
                Edit {
                    path: "project.test_command_fingerprint".into(),
                    value: Some(json!(config::commands::definition_fingerprint(repo, argv))),
                },
                Edit {
                    path: "project.test_command_declined".into(),
                    value: Some(json!(false)),
                },
            ],
            CommandAnswer::Declined => vec![Edit {
                path: "project.test_command_declined".into(),
                value: Some(json!(true)),
            }],
            CommandAnswer::Unasked => Vec::new(),
        };
        match lint {
            LintAnswer::Confirmed(argv) => edits.extend([
                Edit {
                    path: "project.lint_command".into(),
                    value: Some(json!(argv)),
                },
                Edit {
                    path: "project.lint_command_declined".into(),
                    value: None,
                },
            ]),
            // The commands the card showed. An earlier answer it offered again is no longer the
            // project's lint command: removed with its digest, so it can never count as
            // confirmed again without a new answer.
            LintAnswer::Declined(offer) => edits.extend([
                Edit {
                    path: "project.lint_command_declined".into(),
                    value: Some(json!(offer)),
                },
                Edit {
                    path: "project.lint_command".into(),
                    value: None,
                },
                Edit {
                    path: "project.lint_command_fingerprint".into(),
                    value: None,
                },
            ]),
            LintAnswer::Unasked => {}
        }
        self.apply(Some(repo), Some("runtime"), edits, None)?;
        Ok(())
    }

    /// The worktree setup plan for a project. `project.setup` and `project.setup_env` are read
    /// ONLY from Tamma-owned runtime config (`config.set_local` with `scope = "runtime"`),
    /// never from a file inside the repository: a cloned repo could commit `.tamma/local.toml`.
    /// A setup that is present but invalid, or an invalid config, is skipped.
    pub fn worktree_setup_plan(&self, repo: &Path) -> tamma_git::SetupPlan {
        use tamma_git::SetupPlan;
        let Ok(inputs) = self.inputs(Some(repo)) else {
            return SetupPlan::Skip;
        };
        let setup = runtime_value(&inputs.runtime, "project.setup");
        let Some(setup) = setup else {
            return SetupPlan::NoScript;
        };
        let Some(command) = setup.as_str() else {
            return SetupPlan::Skip;
        };
        if config::resolve(&inputs).has_errors() {
            return SetupPlan::Skip;
        }
        let command = command.trim();
        if command.is_empty() {
            return SetupPlan::NoScript;
        }
        let env = match runtime_value(&inputs.runtime, "project.setup_env") {
            None => Vec::new(),
            Some(Value::Array(names)) => names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            Some(_) => return SetupPlan::Skip,
        };
        SetupPlan::Run {
            command: command.to_owned(),
            env,
        }
    }

    /// Whether a new top-level thread in this project gets its own managed worktree
    /// (`project.thread_mode = "worktree"`, the default) or works in the project folder
    /// (`"local"`). Read ONLY from Tamma-owned runtime config, like `project.setup`: a cloned
    /// repository cannot commit its way into the person's own checkout.
    pub fn thread_mode_is_local(&self, repo: &Path) -> bool {
        self.inputs(Some(repo)).is_ok_and(|inputs| {
            runtime_value(&inputs.runtime, "project.thread_mode").and_then(Value::as_str)
                == Some("local")
        })
    }

    pub(crate) fn config_resolve(&self, raw: Value) -> Result<Value> {
        let p: ScopeParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let r = config::resolve(&self.inputs(repo.as_deref())?);
        let key = project_key(repo.as_deref());
        let value = match &p.section {
            Some(s) => config::get_path(&r.value, s)
                .cloned()
                .unwrap_or(Value::Null),
            None => r.value.clone(),
        };
        let generation = self.read(|c| generation(c, &key))?;
        let mut out = json!({
            "digest": r.digest,
            "generation": generation,
            "valid": !r.has_errors(),
            "diagnostics": r.diagnostics,
            "layers": r.layers.iter().map(|l| l.layer.wire()).collect::<Vec<_>>(),
            "studio": r.studio(),
        });
        if p.section.as_deref() == Some("project") {
            if let Some(repo) = &repo {
                out["suggested"] = config::commands::detect(repo);
                if let Ok(git) = tamma_git::Git::system() {
                    if matches!(git.configured_identity(repo), Ok(None)) {
                        out["git_identity_warning"] = json!(tamma_git::runner::IDENTITY_FIX);
                    }
                }
            }
        }
        match p.format.as_deref().unwrap_or("json") {
            "json" => out["value"] = value,
            "toml" => {
                out["toml"] = json!(config::to_toml(&value).map_err(|e| ThreadsError::invalid(
                    format!("not representable as TOML: {e}")
                ))?);
            }
            _ => return Err(ThreadsError::invalid("format must be json or toml")),
        }
        Ok(out)
    }

    pub(crate) fn config_layers(&self, raw: Value) -> Result<Value> {
        let p: ScopeParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let r = config::resolve(&self.inputs(repo.as_deref())?);
        Ok(
            json!({"layers": layers_view(&r), "digest": r.digest, "order": ["builtin", "global", "repo", "local"]}),
        )
    }

    pub(crate) fn config_provenance(&self, raw: Value) -> Result<Value> {
        let p: ProvenanceParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let r = config::resolve(&self.inputs(repo.as_deref())?);
        Ok(r.provenance_of(&p.path))
    }

    pub(crate) fn config_mounts(&self, raw: Value) -> Result<Value> {
        let p: MountsParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let r = config::resolve(&self.inputs(repo.as_deref())?);
        // Trust is granted only by the user's own layers, never by the repository itself.
        let trusted = repo.as_ref().is_some_and(|repo| {
            r.layers
                .iter()
                .filter(|l| matches!(l.layer, Layer::Builtin | Layer::Global))
                .flat_map(|l| {
                    l.doc["config"]["trusted_repos"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                })
                .filter_map(|v| v.as_str().map(PathBuf::from))
                .any(|t| tamma_core::paths::canonicalize(&t).is_ok_and(|t| &t == repo))
        });
        let mut out = config::context_mounts(&r, trusted, p.role.as_deref());
        out["repo_trusted"] = json!(trusted);
        Ok(out)
    }

    pub(crate) fn config_validate(&self, raw: Value) -> Result<Value> {
        let p: ValidateParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let mut inputs = self.inputs(repo.as_deref())?;
        if let Some(content) = &p.content {
            if content.len() > 256 * 1024 {
                return Err(ThreadsError::invalid("content exceeds 256 KiB"));
            }
            let doc = match p.format.as_deref().unwrap_or("toml") {
                "toml" => match config::parse_toml(content, "candidate.toml") {
                    Ok(v) => v,
                    Err(d) => return Ok(json!({"valid": false, "diagnostics": [d]})),
                },
                "json" => match serde_json::from_str::<Value>(content) {
                    Ok(v) if v.is_object() => v,
                    Ok(_) => {
                        return Ok(
                            json!({"valid": false, "diagnostics": [Diagnostic::error("CONFIG.PARSE_ERROR", "", "a config document is a JSON object")]}),
                        )
                    }
                    Err(e) => {
                        let mut d = Diagnostic::error(
                            "CONFIG.PARSE_ERROR",
                            "",
                            format!("invalid JSON: {e}"),
                        );
                        d.line = Some(e.line());
                        d.file = Some("candidate.json".into());
                        return Ok(json!({"valid": false, "diagnostics": [d]}));
                    }
                },
                _ => return Err(ThreadsError::invalid("format must be toml or json")),
            };
            inputs.local_candidate = Some(doc);
            if inputs.repo_root.is_none() {
                // Without a repository the candidate is checked as a standalone top layer.
                for (k, v) in inputs
                    .local_candidate
                    .take()
                    .and_then(|d| d.as_object().cloned())
                    .unwrap_or_default()
                {
                    inputs.runtime.push((k, v));
                }
            }
        }
        let r = config::resolve(&inputs);
        Ok(json!({
            "valid": !r.has_errors(),
            "digest": r.digest,
            "diagnostics": r.diagnostics,
            "round_trip": config::to_toml(&r.value).is_ok(),
        }))
    }

    pub(crate) fn config_set_local(&self, raw: Value) -> Result<Value> {
        let p: SetParams = parse(raw)?;
        valid_path(&p.path)?;
        if p.value.is_null() {
            return Err(ThreadsError::invalid(
                "value must not be null (use config.reset_section to remove)",
            ));
        }
        validate_decisions_write(&p.path, &p.value)?;
        let mut p = p;
        if p.path == "decisions" {
            // Only giving consent sets the version (below), never a copied settings object.
            if let Some(obj) = p.value.as_object_mut() {
                obj.remove(CONSENT_VERSION_KEY);
            }
        }
        let repo = repo_of(p.repo_path.as_ref())?;
        let mut edits = Vec::new();
        // Giving consent records the consent text version it was given under.
        let consenting = match p.path.as_str() {
            "decisions.consent" => p.value == json!(true),
            "decisions" => p.value["consent"] == json!(true),
            _ => false,
        };
        if p.path == "config.studio" {
            if let Some(value) = p.value.get("autonomy") {
                edits.push(Edit {
                    path: "config.autonomy".into(),
                    value: Some(value.clone()),
                });
            }
        }
        edits.push(Edit {
            path: p.path,
            value: Some(p.value),
        });
        if consenting {
            edits.push(Edit {
                path: format!("decisions.{CONSENT_VERSION_KEY}"),
                value: Some(json!(tamma_decide::CONSENT_VERSION)),
            });
        }
        self.apply(
            repo.as_deref(),
            p.scope.as_deref(),
            edits,
            p.expected_generation,
        )
    }

    pub(crate) fn config_reset_section(&self, raw: Value) -> Result<Value> {
        let p: ResetParams = parse(raw)?;
        valid_path(&p.section)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        self.apply(
            repo.as_deref(),
            p.scope.as_deref(),
            vec![Edit {
                path: p.section,
                value: None,
            }],
            p.expected_generation,
        )
    }

    /// Validates the full candidate, then writes layer four and activates a new generation.
    pub(crate) fn apply(
        &self,
        repo: Option<&Path>,
        scope: Option<&str>,
        edits: Vec<Edit>,
        expected: Option<i64>,
    ) -> Result<Value> {
        self.apply_tolerating(repo, scope, edits, expected, &[])
    }

    /// [`Self::apply`], except that new errors at the config paths in `tolerated` do not block
    /// the change. A role prompt reset uses it: removing Tamma's own override row must not fail
    /// because a layer the reset does not touch (and role prompts never read) has a broken
    /// template at the same key.
    pub(crate) fn apply_tolerating(
        &self,
        repo: Option<&Path>,
        scope: Option<&str>,
        edits: Vec<Edit>,
        expected: Option<i64>,
        tolerated: &[String],
    ) -> Result<Value> {
        self.apply_hooked(repo, scope, edits, expected, tolerated, None)
    }

    /// [`Self::apply_tolerating`] with a hook that runs under the config lock once the change
    /// has validated, with the resolved config after it and the runtime rows it leaves. The
    /// hook may still refuse the change; the events it returns commit in the same transaction
    /// as the write, so concurrent changes can never record them out of order.
    pub(crate) fn apply_hooked(
        &self,
        repo: Option<&Path>,
        scope: Option<&str>,
        edits: Vec<Edit>,
        expected: Option<i64>,
        tolerated: &[String],
        hook: Option<ApplyHook<'_>>,
    ) -> Result<Value> {
        let scope = scope.unwrap_or(if repo.is_some() { "local" } else { "runtime" });
        // A person confirming a project's test or lint command (here or on its card) confirms
        // what it runs now: the digest is kept with it, and a change to it asks again.
        let mut edits = edits;
        if let (Some(repo), "runtime") = (repo, scope) {
            for (command, digest) in [
                ("project.test_command", "project.test_command_fingerprint"),
                ("project.lint_command", "project.lint_command_fingerprint"),
            ] {
                let confirmed = edits
                    .iter()
                    .find(|e| e.path == command)
                    .and_then(|e| e.value.as_ref())
                    .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok());
                if !edits.iter().any(|e| e.path == digest) {
                    if let Some(argv) = confirmed {
                        edits.push(Edit {
                            path: digest.into(),
                            value: Some(json!(config::commands::definition_fingerprint(
                                repo, &argv
                            ))),
                        });
                    }
                }
            }
        }
        let local_repo = match (scope, repo) {
            ("local", Some(r)) => Some(r),
            ("local", None) => {
                return Err(ThreadsError::invalid(
                    "scope `local` needs repo_path (local.toml lives in the repository)",
                ));
            }
            ("runtime", _) => None,
            _ => return Err(ThreadsError::invalid("scope must be local or runtime")),
        };
        let _guard = self.config_lock.lock().unwrap_or_else(|p| p.into_inner());
        let key = project_key(repo);
        let current_gen = self.read(|c| generation(c, &key))?;
        if expected.is_some_and(|e| e != current_gen) {
            return Err(ThreadsError::conflict(
                codes::CONFIG_STALE,
                format!("config generation is {current_gen}; reload and retry"),
            )
            .with_detail(json!({"generation": current_gen})));
        }
        let inputs = self.inputs(repo)?;
        let before = config::resolve(&inputs);
        let mut candidate = inputs.clone();
        let mut runtime_rows: Vec<(String, Option<Value>)> = Vec::new();
        let mut sanitized_decisions_row: Option<Value> = None;
        let touches_decisions = edits
            .iter()
            .any(|e| e.path == "decisions" || e.path.starts_with("decisions."));
        if let Some(local_repo) = local_repo {
            let mut doc = config::load_local(local_repo).doc;
            if !doc.is_object() {
                doc = json!({});
            }
            for e in &edits {
                match &e.value {
                    Some(v) => config::set_path(&mut doc, &e.path, v.clone())
                        .map_err(ThreadsError::invalid)?,
                    None => {
                        config::remove_path(&mut doc, &e.path);
                    }
                }
            }
            // Drop unknown decision point keys on save.
            if let Some(decisions) = doc.get_mut("decisions").and_then(Value::as_object_mut) {
                decisions.retain(|k, _| is_active_decision_key(k));
            }
            candidate.local_candidate = Some(doc);
        } else {
            for e in &edits {
                candidate
                    .runtime
                    .retain(|(p, _)| !(p == &e.path || p.starts_with(&format!("{}.", e.path))));
                if let Some(v) = &e.value {
                    candidate.runtime.push((e.path.clone(), v.clone()));
                }
                runtime_rows.push((e.path.clone(), e.value.clone()));
            }
            if touches_decisions {
                // Drop unknown decision point overrides on the next save.
                let stale_paths: Vec<String> = candidate
                    .runtime
                    .iter()
                    .filter(|(p, _)| is_stale_decision_runtime_path(p))
                    .map(|(p, _)| p.clone())
                    .collect();
                for stale in stale_paths {
                    candidate.runtime.retain(|(p, _)| p != &stale);
                    runtime_rows.push((stale, None));
                }
                if !runtime_rows.iter().any(|(p, _)| p == "decisions") {
                    for (p, v) in &mut candidate.runtime {
                        if p == "decisions" {
                            if let Some(obj) = v.as_object_mut() {
                                let before_len = obj.len();
                                obj.retain(|k, _| is_active_decision_key(k));
                                if obj.len() != before_len {
                                    sanitized_decisions_row = Some(Value::Object(obj.clone()));
                                }
                            }
                        }
                    }
                }
            }
        }
        let after = config::resolve(&candidate);
        let errors: Vec<&Diagnostic> = introduced(&before, &after)
            .into_iter()
            .filter(|d| !tolerated.contains(&d.path))
            .collect();
        if !errors.is_empty() {
            let code = rejection_code(&errors);
            let summary: Vec<Value> = errors
                .iter()
                .map(|d| json!({"code": d.code, "path": d.path}))
                .collect();
            let detail: Vec<Value> = errors.iter().map(|d| json!(d)).collect();
            self.tx(|tx| {
                ev(
                    "CONFIG.VALIDATION.FAILED",
                    json!({"projectKey": key_label(&key), "scope": scope, "code": code, "errors": summary, "activeGeneration": current_gen}),
                )
                .tag("projectKey", &key_label(&key))
                .emit(tx)
            })?;
            return Err(ThreadsError::invalid_coded(
                code,
                "config change rejected; the last valid config stays active",
            )
            .with_detail(json!({"diagnostics": detail, "generation": current_gen})));
        }
        let extra = match hook {
            Some(hook) => hook(&after, &candidate.runtime)?,
            None => Vec::new(),
        };
        // Side effect (file write) first for `local`, then the activation commit; a crash in
        // between leaves a valid file that the next resolve picks up.
        if let (Some(local_repo), Some(doc)) = (local_repo, &candidate.local_candidate) {
            write_local(local_repo, doc)?;
        }
        let new_gen = current_gen + 1;
        let paths: Vec<String> = edits.iter().map(|e| e.path.clone()).collect();
        self.tx(|tx| {
            for (path, value) in &runtime_rows {
                tx.execute(
                    "DELETE FROM config_runtime WHERE project_key = ?1 AND (path = ?2 OR path LIKE ?2 || '.%')",
                    params![key, path],
                )?;
                if let Some(v) = value {
                    tx.execute(
                        "INSERT INTO config_runtime (project_key, path, value, updated_at) VALUES (?1, ?2, ?3, ?4)",
                        params![key, path, v.to_string(), now()],
                    )?;
                }
            }
            if let Some(cleaned) = &sanitized_decisions_row {
                tx.execute(
                    "UPDATE config_runtime SET value = ?2, updated_at = ?3 WHERE project_key = ?1 AND path = 'decisions'",
                    params![key, cleaned.to_string(), now()],
                )?;
            }
            tx.execute(
                "INSERT INTO config_snapshots (project_key, generation, digest, activated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (project_key) DO UPDATE SET generation = excluded.generation, digest = excluded.digest, activated_at = excluded.activated_at",
                params![key, new_gen, after.digest, now()],
            )?;
            let label = key_label(&key);
            ev(
                "CONFIG.CHANGE.APPLIED",
                json!({
                    "config": after.studio(),
                    "projectKey": label,
                    "scope": scope,
                    "paths": paths,
                    "generation": new_gen,
                    "digest": after.digest,
                }),
            )
            .tag("projectKey", &label)
            .emit(tx)?;
            ev(
                "CONFIG.SNAPSHOT.ACTIVATED",
                json!({"projectKey": label, "generation": new_gen, "digest": after.digest, "previousDigest": before.digest}),
            )
            .tag("projectKey", &label)
            .emit(tx)?;
            for e in extra {
                e.emit(tx)?;
            }
            Ok(())
        })?;
        let provenance: Vec<Value> = edits.iter().map(|e| after.provenance_of(&e.path)).collect();
        Ok(json!({
            "applied": true,
            "scope": scope,
            "generation": new_gen,
            "digest": after.digest,
            "provenance": provenance,
            "diagnostics": after.diagnostics,
        }))
    }
}
