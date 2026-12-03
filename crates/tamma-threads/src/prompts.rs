//! `config.prompts` / `config.prompt_set` / `config.prompt_reset`: the SaaS role+action prompt
//! store as Settings → Agents → Prompts shows it. Edits write the user layer
//! (`~/.tamma/templates/prompts/roles/<role>/<action>.md`); reset removes that file. Project
//! overrides stay repository files (`<repo>/.tamma/templates/prompts/…`) under the usual
//! project-layer rules, and Settings never writes them.

use std::path::Path;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::catalog::repo_of;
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
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetParams {
    role: String,
    action: String,
    #[serde(default)]
    repo_path: Option<String>,
}

/// Only entries the vendored store knows can be edited (keeps the user layer tidy and the
/// file path plain).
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

/// Refuses a symlink anywhere between the user layer root and the prompt file.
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

impl Threads {
    fn global_dir(&self) -> Result<&Path> {
        self.cfg.global_dir.as_deref().ok_or_else(|| {
            ThreadsError::internal("the user config folder is not available in this daemon")
        })
    }

    fn prompt_entry(&self, repo: Option<&Path>, role: &str, action: &str) -> Result<Value> {
        let r = config::resolve(&self.inputs(repo)?);
        let entry = role_prompts::list(&r)
            .into_iter()
            .find(|e| e["role"] == role && e["action"] == action)
            .ok_or_else(|| {
                ThreadsError::not_found(format!("no prompt for `{role}/{action}`"))
                    .with_data(json!({"code": codes::PROMPT_NOT_FOUND}))
            })?;
        Ok(entry)
    }

    pub(crate) fn config_prompts(&self, raw: Value) -> Result<Value> {
        let p: ListParams = parse(raw)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let r = config::resolve(&self.inputs(repo.as_deref())?);
        let stages: Vec<Value> = tamma_workflows::role_prompts::STAGE_PROMPTS
            .iter()
            .map(|s| json!({"stage": s.stage, "role": s.role, "action": s.action}))
            .collect();
        Ok(json!({
            "repository": "Tam-ma/tamma",
            "commit": role_prompts::SAAS_PROMPTS_COMMIT,
            "prompts": role_prompts::list(&r),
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
        if let Err(e) = config::placeholders(&p.body) {
            return Err(ThreadsError::invalid_coded("CONFIG.TEMPLATE_SYNTAX", e));
        }
        let repo = repo_of(p.repo_path.as_ref())?;
        let root = self.global_dir()?;
        let file = role_prompts::user_file(root, &p.role, &p.action);
        {
            let _guard = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
            no_symlinks(root, &file)?;
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            no_symlinks(root, &file)?;
            let tmp = file.with_extension("md.tmp");
            std::fs::write(&tmp, p.body.as_bytes())?;
            std::fs::rename(&tmp, &file)?;
        }
        self.prompt_entry(repo.as_deref(), &p.role, &p.action)
    }

    pub(crate) fn config_prompt_reset(&self, raw: Value) -> Result<Value> {
        let p: ResetParams = parse(raw)?;
        known(&p.role, &p.action)?;
        let repo = repo_of(p.repo_path.as_ref())?;
        let root = self.global_dir()?;
        let file = role_prompts::user_file(root, &p.role, &p.action);
        {
            let _guard = self.config_lock.lock().unwrap_or_else(|e| e.into_inner());
            no_symlinks(root, &file)?;
            match std::fs::remove_file(&file) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        self.prompt_entry(repo.as_deref(), &p.role, &p.action)
    }

    /// The rendered prompt a stage's turn receives for `role` + `action`, resolved through this
    /// project's layers. Fails loudly (`PROMPT.NOT_FOUND`) when nothing answers.
    pub fn role_prompt(&self, repo: Option<&Path>, role: &str, action: &str) -> Result<String> {
        let r = config::resolve(&self.inputs(repo)?);
        role_prompts::render(&r, role, action).map_err(|e| {
            ThreadsError::coded(
                tamma_core::ErrorCode::Internal,
                codes::PROMPT_NOT_FOUND,
                e.to_string(),
            )
        })
    }
}
