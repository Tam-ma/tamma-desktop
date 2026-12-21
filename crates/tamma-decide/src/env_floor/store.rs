//! Where labels live (`<state root>/environments.json`) and how targets are discovered.
//!
//! Discovery reads only names: `Host` names from `~/.ssh/config`, and context names plus
//! `current-context` from the kube config. Nothing else from those files is kept, logged or
//! returned (no keys, tokens or passwords).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::EnvLabels;
use crate::matrix::host_disk;

/// File name of the labels under the state root.
pub const LABELS_FILE: &str = "environments.json";
/// Most labels accepted.
pub const MAX_TARGETS: usize = 2000;
const MAX_FILE: u64 = 1024 * 1024;
const MAX_NAME: usize = 256;

static STATE_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// Pins the state root for this process (the daemon calls it once at start). Until then,
/// `$TAMMA_HOME` or `~/.tamma` is used.
pub fn set_state_root(root: &Path) {
    let _ = STATE_ROOT.set(root.to_path_buf());
}

fn home() -> Option<PathBuf> {
    host_disk::var_os("HOME")
        .or_else(|| host_disk::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Tamma's state root for this process, without creating anything.
pub fn state_root() -> Option<PathBuf> {
    STATE_ROOT.get().cloned().or_else(|| {
        host_disk::var_os(tamma_core::paths::TAMMA_HOME_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home().map(|h| h.join(".tamma")))
    })
}

/// The labels file for this process, without creating anything.
pub fn labels_path() -> Option<PathBuf> {
    Some(state_root()?.join(LABELS_FILE))
}

/// Loads labels. A missing, oversized or unreadable file means no labels (everything `prod`).
pub fn load_labels(path: &Path) -> EnvLabels {
    let Ok(meta) = std::fs::metadata(path) else {
        return EnvLabels::default();
    };
    if meta.len() > MAX_FILE {
        return EnvLabels::default();
    }
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= MAX_NAME && !name.chars().any(char::is_control)
}

/// Validates and atomically writes labels (owner-only on Unix). Duplicates keep the last.
pub fn save_labels(path: &Path, labels: &EnvLabels) -> Result<EnvLabels, String> {
    if labels.targets.len() > MAX_TARGETS {
        return Err(format!("at most {MAX_TARGETS} targets can be labeled"));
    }
    let mut clean = EnvLabels::default();
    for l in &labels.targets {
        if !valid_name(&l.name) {
            return Err(format!(
                "each target name must be 1-{MAX_NAME} characters without control characters"
            ));
        }
        let mut l = l.clone();
        l.name = l.name.trim().to_owned();
        clean
            .targets
            .retain(|o| !(o.kind == l.kind && o.name.eq_ignore_ascii_case(&l.name)));
        clean.targets.push(l);
    }
    // Strings, booleans and fieldless enums serialized into memory: this cannot fail.
    let bytes = serde_json::to_vec_pretty(&clean).expect("environment labels serialize to JSON");
    let dir = path
        .parent()
        .ok_or_else(|| "the labels file has no folder".to_owned())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!(".{LABELS_FILE}.{}.tmp", uuid::Uuid::now_v7()));
    let write_and_rename = || -> Result<(), String> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        // The helper owns the file and closes it before the rename.
        write_temporary_labels(opts.open(&tmp), &bytes)?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    };
    if let Err(e) = write_and_rename() {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(clean)
}

fn write_temporary_labels(
    opened: std::io::Result<std::fs::File>,
    bytes: &[u8],
) -> Result<(), String> {
    let mut file = opened.map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())
}

fn read_small(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// `Host` names from an ssh config (patterns with `*`, `?` or `!` are skipped).
pub(crate) fn ssh_hosts_from(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        // `#` starts a comment, also after the host names.
        let line = line.split('#').next().unwrap_or("").trim();
        let (key, rest) = match line.split_once(|c: char| c.is_whitespace() || c == '=') {
            Some((k, r)) => (
                k,
                r.trim_start_matches(|c: char| c.is_whitespace() || c == '='),
            ),
            None => continue,
        };
        if !key.eq_ignore_ascii_case("host") {
            continue;
        }
        for name in rest.split_whitespace() {
            let name = name.trim_matches('"');
            if valid_name(name)
                && !name.contains(['*', '?', '!'])
                && !out.iter().any(|o| o.eq_ignore_ascii_case(name))
            {
                out.push(name.to_owned());
            }
        }
    }
    out
}

/// SSH host names from `~/.ssh/config`.
pub fn discover_ssh_hosts() -> Vec<String> {
    home()
        .and_then(|h| read_small(&h.join(".ssh").join("config")))
        .map(|t| ssh_hosts_from(&t))
        .unwrap_or_default()
}

fn kube_config_paths() -> Vec<PathBuf> {
    if let Some(v) = host_disk::var_os("KUBECONFIG").filter(|v| !v.is_empty()) {
        return std::env::split_paths(&v).collect();
    }
    home()
        .map(|h| vec![h.join(".kube").join("config")])
        .unwrap_or_default()
}

fn unquote(v: &str) -> &str {
    let v = v.trim();
    let v = v.split(" #").next().unwrap_or(v).trim();
    v.trim_matches(|c| c == '"' || c == '\'')
}

/// Context names and the current context from a kube config, by line scan (no YAML parse,
/// so nothing else in the file is ever held).
pub(crate) fn kube_from(text: &str) -> (Vec<String>, Option<String>) {
    let mut contexts: Vec<String> = Vec::new();
    let mut current = None;
    let mut in_contexts = false;
    // Column of the keys of the current `contexts` item (`- context:` / `- name:`), at any
    // indentation.
    let mut key_col: Option<usize> = None;
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let trimmed = line.trim_start();
        if indent == 0 && !trimmed.starts_with('-') {
            in_contexts = line.trim_end() == "contexts:";
            key_col = None;
            if let Some(v) = line.strip_prefix("current-context:") {
                let v = unquote(v);
                current = valid_name(v).then(|| v.to_owned());
            }
            continue;
        }
        if !in_contexts {
            continue;
        }
        let key = if let Some(after) = trimmed.strip_prefix('-') {
            let item = after.trim_start();
            key_col = Some(indent + 1 + (after.len() - item.len()));
            item
        } else if Some(indent) == key_col {
            trimmed
        } else {
            continue;
        };
        if let Some(v) = key.strip_prefix("name:") {
            let v = unquote(v);
            if valid_name(v) && !contexts.iter().any(|c| c == v) {
                contexts.push(v.to_owned());
            }
        }
    }
    (contexts, current)
}

/// Context names from the kube config(s).
pub fn discover_kube_contexts() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in kube_config_paths() {
        if let Some(text) = read_small(&p) {
            for c in kube_from(&text).0 {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// The kube config's current context (the first file that sets one), if it can be read.
pub fn kube_current_context() -> Option<String> {
    kube_config_paths()
        .iter()
        .filter_map(|p| read_small(p))
        .find_map(|t| kube_from(&t).1)
}

#[cfg(test)]
#[path = "../../tests/unit/temporary_labels.rs"]
mod temporary_labels;
