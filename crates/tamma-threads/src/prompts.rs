//! `config.prompts` / `config.prompt_set` / `config.prompt_reset`: the SaaS role+action prompt
//! store as Settings → Agents → Prompts shows it.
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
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

/// Only entries the vendored store knows can be edited (keeps paths and keys plain).
fn known(role: &str, action: &str) -> Result<()> {
    let ok = role_prompts::valid_name(role)
        && role_prompts::valid_name(action)
        && role_prompts::SAAS_PROMPTS
            .iter()
            .any(|(r, a, _)| *r == role && *a == action);
    if ok {
        Ok(())
    } else {
        Err(ThreadsError::invalid_coded(
            codes::PROMPT_UNKNOWN,
            format!("unknown prompt `{role}/{action}`"),
        ))
    }
}

/// Refuses a symlink anywhere between the user layer root and `file`.
fn no_symlinks(root: &Path, file: &Path) -> Result<()> {
    let mut cur = root.to_path_buf();
    let rel = file.strip_prefix(root).map_err(|_| {
        ThreadsError::invalid("prompt file must live inside the user config folder")
    })?;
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

/// Writes `body` to `file` through a fresh temp file (`create_new`, so an existing path,
/// symlink or not, is never followed) and an atomic rename; the temp file never outlives a
/// failure.
fn write_atomic(file: &Path, body: &[u8]) -> Result<()> {
    let dir = file
        .parent()
        .ok_or_else(|| ThreadsError::internal("prompt file has no folder"))?;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp: PathBuf = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::now_v7().simple()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(body)?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, file));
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
    /// the user folder and the built-in store. Repository files are not read.
    pub(crate) fn prompt_layers(&self, repo: Option<&Path>) -> Result<role_prompts::Layers> {
        let runtime = match repo {
            Some(repo) => self.inputs(Some(repo))?.runtime,
            None => Vec::new(),
        };
        Ok(role_prompts::Layers::load(
            self.cfg.global_dir.as_deref(),
            &runtime,
        ))
    }

    fn prompt_entry(&self, repo: Option<&Path>, role: &str, action: &str) -> Result<Value> {
        role_prompts::entry(&self.prompt_layers(repo)?, role, action).ok_or_else(|| {
            ThreadsError::not_found(format!("no prompt for `{role}/{action}`"))
                .with_data(json!({"code": codes::PROMPT_NOT_FOUND}))
        })
    }

    pub(crate) fn config_prompts(&self, raw: Value) -> Result<Value> {
        let p: ListParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let layers = self.prompt_layers(repo.as_deref())?;
        let stages: Vec<Value> = tamma_workflows::role_prompts::STAGE_PROMPTS
            .iter()
            .map(|s| json!({"stage": s.stage, "role": s.role, "action": s.action}))
            .collect();
        Ok(json!({
            "repository": "Tam-ma/tamma",
            "commit": role_prompts::SAAS_PROMPTS_COMMIT,
            "prompts": role_prompts::list(&layers),
            "stages": stages,
            "wire_roles": role_prompts::WIRE_ROLES
                .iter()
                .map(|(from, to)| json!({"role": from, "wire_role": to}))
                .collect::<Vec<_>>(),
        }))
    }

    pub(crate) fn config_prompt_set(&self, raw: Value) -> Result<Value> {
        let p: SetParams = parse(raw)?;
        known(&p.role, &p.action)?;
        if p.body.trim().is_empty() {
            return Err(ThreadsError::invalid(
                "a prompt must not be empty (reset it to use the built-in one)",
            ));
        }
        if p.body.len() > MAX_PROMPT_BYTES {
            return Err(ThreadsError::invalid(format!(
                "a prompt is limited to {MAX_PROMPT_BYTES} bytes"
            )));
        }
        check_renders(&p.role, &p.action, &p.body)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        match scope_of(p.scope.as_deref(), repo.as_deref())? {
            Scope::User => {
                let root = self.global_dir()?;
                let file = role_prompts::user_file(root, &p.role, &p.action);
                let _guard = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
                no_symlinks(root, &file)?;
                if let Some(dir) = file.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                no_symlinks(root, &file)?;
                write_atomic(&file, p.body.as_bytes())?;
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
        known(&p.role, &p.action)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        match scope_of(p.scope.as_deref(), repo.as_deref())? {
            Scope::User => {
                let root = self.global_dir()?;
                let file = role_prompts::user_file(root, &p.role, &p.action);
                let _guard = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
                no_symlinks(root, &file)?;
                match std::fs::remove_file(&file) {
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
    /// `PROMPT.TEMPLATE_INVALID` when the prompt that answered does not render.
    pub fn role_prompt(&self, repo: Option<&Path>, role: &str, action: &str) -> Result<String> {
        role_prompts::render(&self.prompt_layers(repo)?, role, action).map_err(|e| {
            let code = match e {
                role_prompts::PromptError::NotFound { .. } => codes::PROMPT_NOT_FOUND,
                role_prompts::PromptError::Template { .. } => codes::PROMPT_TEMPLATE,
            };
            ThreadsError::coded(tamma_core::ErrorCode::Internal, code, e.to_string())
        })
    }
}
