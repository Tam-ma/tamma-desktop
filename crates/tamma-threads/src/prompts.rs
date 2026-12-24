//! `config.prompts` / `config.prompt` / `config.prompt_set` / `config.prompt_reset`: the SaaS
//! role+action prompt store as Settings → Automation → Prompts shows it.
//!
//! `config.prompts` lists the prompts without their text, in pages that fit a reply however
//! many prompts there are; `config.prompt` returns one prompt's text for the editor. A reply
//! over the IPC frame is refused whole, so neither ever builds one.
//!
//! Role prompts are agent instructions, so they come only from Tamma-owned layers:
//! - `scope = "user"` (default) writes `~/.tamma/templates/prompts/roles/<role>/<action>.md`;
//! - `scope = "project"` (needs `repo_path`) writes a runtime row in Tamma's own state, keyed by
//!   the project, like other runtime-only project settings.
//!
//! Files a repository commits (`<repo>/.tamma/templates/…`, `<repo>/.tamma/local.toml`) are
//! never read for role prompts. Reset removes the override at the given scope.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::catalog::{repo_of, Edit};
use crate::config::{self, role_prompts};
use crate::error::{codes, Result, ThreadsError};
use crate::service::{parse, Threads};

/// Same bound the config loader enforces on every layer file.
const MAX_PROMPT_BYTES: usize = 256 * 1024;

/// The most bytes of entries one `config.prompts` page carries: a quarter of the frame, less on
/// the first page when the store's refused and downloading keys take more of it.
const LIST_PAGE_BYTES: usize = tamma_core::MAX_FRAME_BYTES / 4;

/// The most bytes one reply's result may take as JSON, leaving room for the envelope.
const PROMPT_REPLY_BYTES: usize = tamma_core::MAX_FRAME_BYTES - 16 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    repo_path: Option<String>,
    /// The `next_after` of the page before; none for the first page.
    #[serde(default)]
    after: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetParams {
    role: String,
    action: String,
    #[serde(default)]
    repo_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetParams {
    role: String,
    action: String,
    body: String,
    #[serde(default)]
    repo_path: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetParams {
    role: String,
    action: String,
    #[serde(default)]
    repo_path: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    User,
    Project,
}

fn scope_of(raw: Option<&str>, repo: Option<&Path>) -> Result<Scope> {
    match raw.unwrap_or("user") {
        "user" => Ok(Scope::User),
        "project" if repo.is_some() => Ok(Scope::Project),
        "project" => Err(ThreadsError::invalid(
            "scope `project` needs repo_path (the project the override belongs to)",
        )),
        _ => Err(ThreadsError::invalid("scope must be `user` or `project`")),
    }
}

/// Only entries known in the R2 prompt store (or already overridden locally) can be edited,
/// keeping paths and keys plain.
fn known(layers: &role_prompts::Layers, role: &str, action: &str) -> Result<()> {
    let k = role_prompts::key(role, action);
    // An action the store lists but whose text this app could not use can get an edit too:
    // that is how the person replaces the general prompt it falls back to. So can one whose
    // file is still downloading: the person's own text answers without waiting for it.
    let ok = role_prompts::valid_name(role)
        && role_prompts::valid_name(action)
        && (layers.builtin.contains_key(&k)
            || layers.user.contains_key(&k)
            || layers.project.contains_key(&k)
            || layers.store_gap(role, action).is_some()
            || layers
                .store
                .downloading
                .contains(&format!("{role}/{action}")));
    if ok {
        return Ok(());
    }
    let why = match layers.store_state(role_prompts::wire_role(role), action) {
        role_prompts::StoreState::NotDownloaded => {
            " (Tamma's prompts have not been downloaded on this computer)".to_owned()
        }
        role_prompts::StoreState::Refused { refused, listed } => format!(
            " (Tamma downloaded its prompt store, but this version of Tamma could not use {refused} of its {listed} prompts)"
        ),
        role_prompts::StoreState::Loaded => String::new(),
    };
    Err(ThreadsError::invalid_coded(
        codes::PROMPT_UNKNOWN,
        format!("unknown prompt `{role}/{action}`{why}"),
    ))
}

impl Threads {
    /// Logs, once per role, action and reason in this daemon, that a stage uses the role's
    /// general prompt because the store's own prompt for the action is not usable here. Names
    /// and the reason code only, escaped.
    fn log_fallback_once(&self, role: &str, action: &str, reason: role_prompts::FallbackReason) {
        let first = self
            .fallback_logged
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(format!("{role}/{action}\0{}", reason.code()));
        if first {
            tracing::warn!(
                role = %role.escape_debug(),
                action = %action.escape_debug(),
                reason = reason.code(),
                "a stage uses its role's general prompt: the store's prompt for this action is not usable here"
            );
        }
    }
}

/// Refuses a symlink anywhere along `rel` below the user layer `root`.
fn no_symlinks(root: &Path, rel: &Path) -> Result<()> {
    let mut cur = root.to_path_buf();
    for part in rel.components() {
        cur.push(part);
        if std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(ThreadsError::invalid(
                "the user prompt folder contains a symbolic link; Tamma does not write through it",
            ));
        }
    }
    Ok(())
}

/// Writes `body` to `dir/name` through a fresh temp file (`create_new`, so an existing path,
/// symlink or not, is never followed) and an atomic rename; the temp file never outlives a
/// failure.
fn write_atomic(dir: &Path, name: &str, body: &[u8]) -> Result<()> {
    let file = dir.join(name);
    let tmp: PathBuf = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::now_v7().simple()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(body)?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, &file));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// A prompt edit must render the way a stage will render it.
fn check_renders(role: &str, action: &str, body: &str) -> Result<()> {
    config::placeholders(body)
        .and_then(|_| role_prompts::render_template(body, role).map(|_| ()))
        .map_err(|e| {
            ThreadsError::invalid_coded(
                "CONFIG.TEMPLATE_SYNTAX",
                format!("prompt `{role}/{action}` does not render: {e}"),
            )
        })
}

impl Threads {
    fn global_dir(&self) -> Result<&Path> {
        self.cfg.global_dir.as_deref().ok_or_else(|| {
            ThreadsError::internal("the user config folder is not available in this daemon")
        })
    }

    /// The Tamma-owned prompt layers for a project (or none): runtime rows for the project,
    /// the user folder, and the verified R2 prompt store. Repository files are not read.
    pub(crate) fn prompt_layers(&self, repo: Option<&Path>) -> Result<role_prompts::Layers> {
        self.prompt_layers_of(repo, &self.store_prompts())
    }

    /// [`Self::prompt_layers`] over one snapshot of the store, so a reply built from the same
    /// snapshot never mixes two store versions.
    fn prompt_layers_of(
        &self,
        repo: Option<&Path>,
        loaded: &tamma_workflows::flow_store::LoadedPrompts,
    ) -> Result<role_prompts::Layers> {
        let runtime = match repo {
            Some(repo) => self.inputs(Some(repo))?.runtime,
            None => Vec::new(),
        };
        let store = role_prompts::StoreStatus {
            downloaded: loaded.seq.is_some(),
            listed: loaded.listed,
            refused: loaded.refused.clone(),
            downloading: loaded.downloading.clone(),
            off: loaded.store_off,
        };
        Ok(role_prompts::Layers::load(
            self.cfg.global_dir.as_deref(),
            &runtime,
            loaded.to_role_map(),
        )
        .with_store(store))
    }

    /// Looks up a local project or user override (project → user only; never falls back to the
    /// R2 store base) for an Engine 13 `stage_prompts` part (`role` or `action`).
    pub fn lookup_stage_prompt_override(
        &self,
        repo: Option<&Path>,
        kind: tamma_workflows::stage_prompts::PromptPartKind,
        name: &str,
        wire_role: &str,
    ) -> Option<String> {
        let layers = self.prompt_layers(repo).ok()?;
        let k = match kind {
            tamma_workflows::stage_prompts::PromptPartKind::Role => {
                role_prompts::key(name, role_prompts::SYSTEM_ACTION)
            }
            tamma_workflows::stage_prompts::PromptPartKind::Action => {
                role_prompts::key(wire_role, name)
            }
            tamma_workflows::stage_prompts::PromptPartKind::Step => return None,
        };
        layers.winning_override(&k)
    }

    /// The list entry (no text) for a pair [`known`] accepted, or `None` if a reset cleared a
    /// local-only override with no backing R2 store entry.
    fn prompt_entry(&self, repo: Option<&Path>, role: &str, action: &str) -> Result<Value> {
        let layers = self.prompt_layers(repo)?;
        Ok(
            role_prompts::summary(&layers, role, action).unwrap_or_else(|| {
                json!({
                    "role": role,
                    "action": action,
                    "key": role_prompts::key(role, action),
                    "reset": true,
                })
            }),
        )
    }

    pub(crate) fn config_prompts(&self, raw: Value) -> Result<Value> {
        let p: ListParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let store = self.store_prompts();
        let layers = self.prompt_layers_of(repo.as_deref(), &store)?;
        let stages: Vec<Value> = tamma_workflows::role_prompts::STAGE_PROMPTS
            .iter()
            .map(|s| json!({"stage": s.stage, "role": s.role, "action": s.action}))
            .collect();
        let mut out = json!({
            "source": "r2_store",
            "seq": store.seq,
            "stages": stages,
            "wire_roles": role_prompts::WIRE_ROLES
                .iter()
                .map(|(from, to)| json!({"role": from, "wire_role": to}))
                .collect::<Vec<_>>(),
        });
        // The index's refused and downloading keys come once, with the first page: a signed
        // index can make them most of a frame on their own.
        if p.after.is_none() {
            out["downloading"] = json!(store.downloading);
            out["refused"] = json!(store.refused);
        }
        // The entries get what the rest of the reply leaves, at most a quarter frame.
        let rest = out.to_string().len();
        let budget = LIST_PAGE_BYTES.min(PROMPT_REPLY_BYTES.saturating_sub(rest));
        let (prompts, next_after) = role_prompts::list_page(&layers, p.after.as_deref(), budget);
        out["prompts"] = json!(prompts);
        out["next_after"] = json!(next_after);
        Ok(out)
    }

    /// One prompt with its text, for the editor.
    pub(crate) fn config_prompt(&self, raw: Value) -> Result<Value> {
        let p: GetParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let layers = self.prompt_layers(repo.as_deref())?;
        known(&layers, &p.role, &p.action)?;
        let entry = role_prompts::detail(&layers, &p.role, &p.action).ok_or_else(|| {
            ThreadsError::invalid_coded(
                codes::PROMPT_UNKNOWN,
                format!("unknown prompt `{}/{}`", p.role, p.action),
            )
        })?;
        let size = entry.to_string().len();
        if size > PROMPT_REPLY_BYTES {
            return Err(ThreadsError::coded(
                tamma_core::ErrorCode::FrameTooLarge,
                codes::PROMPT_TOO_LARGE,
                format!(
                    "prompt `{}/{}` is {size} bytes to send, more than one reply carries ({PROMPT_REPLY_BYTES})",
                    p.role, p.action
                ),
            ));
        }
        Ok(entry)
    }

    pub(crate) fn config_prompt_set(&self, raw: Value) -> Result<Value> {
        let p: SetParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let layers = self.prompt_layers(repo.as_deref())?;
        known(&layers, &p.role, &p.action)?;
        if p.body.trim().is_empty() {
            return Err(ThreadsError::invalid(
                "a prompt must not be empty (reset it to use the store one)",
            ));
        }
        if p.body.len() > MAX_PROMPT_BYTES {
            return Err(ThreadsError::invalid(format!(
                "a prompt is limited to {MAX_PROMPT_BYTES} bytes"
            )));
        }
        check_renders(&p.role, &p.action, &p.body)?;
        match scope_of(p.scope.as_deref(), repo.as_deref())? {
            Scope::User => {
                let root = self.global_dir()?;
                let dir_rel = role_prompts::user_dir_rel(&p.role);
                let name = role_prompts::user_file_name(&p.action);
                let rel = dir_rel.join(&name);
                let _guard = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
                no_symlinks(root, &rel)?;
                std::fs::create_dir_all(root.join(&dir_rel))?;
                no_symlinks(root, &rel)?;
                write_atomic(&root.join(&dir_rel), &name, p.body.as_bytes())?;
            }
            Scope::Project => {
                self.apply(
                    repo.as_deref(),
                    Some("runtime"),
                    vec![Edit {
                        path: role_prompts::runtime_path(&p.role, &p.action),
                        value: Some(config::Asset::new(p.body.clone()).to_value()),
                    }],
                    None,
                )?;
            }
        }
        self.prompt_entry(repo.as_deref(), &p.role, &p.action)
    }

    pub(crate) fn config_prompt_reset(&self, raw: Value) -> Result<Value> {
        let p: ResetParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let layers = self.prompt_layers(repo.as_deref())?;
        known(&layers, &p.role, &p.action)?;
        match scope_of(p.scope.as_deref(), repo.as_deref())? {
            Scope::User => {
                let root = self.global_dir()?;
                let rel = role_prompts::user_dir_rel(&p.role)
                    .join(role_prompts::user_file_name(&p.action));
                let _guard = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
                no_symlinks(root, &rel)?;
                match std::fs::remove_file(root.join(&rel)) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Scope::Project => {
                let path = role_prompts::runtime_path(&p.role, &p.action);
                let present = self
                    .prompt_layers(repo.as_deref())?
                    .project
                    .contains_key(&role_prompts::key(&p.role, &p.action));
                if present {
                    // Only the override row goes away. Lower config layers may hold a broken
                    // template at the same key; role prompts never read those (and a broken
                    // user edit still fails loudly at use), so their errors must not block it.
                    let tolerated = [path.clone()];
                    self.apply_tolerating(
                        repo.as_deref(),
                        Some("runtime"),
                        vec![Edit { path, value: None }],
                        None,
                        &tolerated,
                    )?;
                }
            }
        }
        self.prompt_entry(repo.as_deref(), &p.role, &p.action)
    }

    /// The rendered prompt a stage's turn receives for `role` + `action`, from this project's
    /// Tamma-owned layers. Fails loudly: `PROMPT.NOT_FOUND` when nothing answers,
    /// `PROMPT.DOWNLOADING` (detail `keys`: the store's keys it waits for) when the prompt store
    /// may still bring what it needs, `PROMPT.TEMPLATE_INVALID` when the prompt that answered
    /// does not render.
    pub fn role_prompt(&self, repo: Option<&Path>, role: &str, action: &str) -> Result<String> {
        let layers = self.prompt_layers(repo)?;
        let text = role_prompts::render(&layers, role, action).map_err(|e| match &e {
            role_prompts::PromptError::Downloading { keys, .. } => ThreadsError::coded(
                tamma_core::ErrorCode::Conflict,
                codes::PROMPT_DOWNLOADING,
                e.to_string(),
            )
            .with_detail(serde_json::json!({ "keys": keys })),
            role_prompts::PromptError::NotFound { .. } => ThreadsError::coded(
                tamma_core::ErrorCode::Internal,
                codes::PROMPT_NOT_FOUND,
                e.to_string(),
            ),
            role_prompts::PromptError::Template { .. } => ThreadsError::coded(
                tamma_core::ErrorCode::Internal,
                codes::PROMPT_TEMPLATE,
                e.to_string(),
            ),
        })?;
        // Logged only when the stage runs on it, never while it waits for its own.
        if let Ok(p) = role_prompts::resolve(&layers, role, action) {
            if let Some(reason) = p.fallback {
                self.log_fallback_once(&p.role, &p.action, reason);
            }
        }
        Ok(text)
    }
}
