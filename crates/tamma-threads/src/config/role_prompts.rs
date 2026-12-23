//! The role+action prompt store (fetched from the signed R2 flow/prompt store, never vendored
//! into the app binary) and its local override resolution.
//!
//! Each entry is keyed `roles/<wire role>/<action>`, plus `roles/<wire role>/_system`. Role
//! prompts are agent instructions, so they resolve **only from Tamma-owned layers**; a file a
//! cloned repository commits (`<repo>/.tamma/templates/…` or `<repo>/.tamma/local.toml`) is never
//! read. A role+action request resolves in this order:
//! 1. the project layer: Tamma's own per-project override (runtime config rows in Tamma's
//!    state, keyed by project, written by Desktop);
//! 2. the user layer (`~/.tamma/templates/prompts/roles/<role>/<action>.md`);
//! 3. the cached R2 store prompt (`prompts/<role>/<action>.md`, verified by sha256);
//! 4. the role's `_system` prompt (through the same three layers);
//! 5. otherwise a loud error (no built-in vendored fallback; if offline with no cached store,
//!    tells the person to connect to the internet once).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Map, Value};

use super::Layer;

/// The action name of a role's system prompt.
pub const SYSTEM_ACTION: &str = "_system";

/// Canonical SaaS wire roles supported by Desktop and Brain.
pub const KNOWN_WIRE_ROLES: &[&str] = &[
    "architect",
    "dba",
    "developer",
    "devops",
    "pentester",
    "product_owner",
    "project_manager",
    "researcher",
    "scrum_master",
    "security",
    "senior_developer",
    "sre",
    "support",
    "tech_writer",
    "tester",
    "ux_designer",
];

/// Desktop role names → SaaS wire roles. The alias table ([`super::builtin::ALIASES`]) maps
/// wire roles onto Desktop roles many-to-one; this is the reverse pick. A wire role maps to
/// itself.
pub const WIRE_ROLES: &[(&str, &str)] = &[
    ("implementer", "developer"),
    ("coder", "developer"),
    ("debugger", "developer"),
    ("reviewer", "senior_developer"),
    ("lead", "senior_developer"),
    ("writer", "tech_writer"),
    ("tech-writer", "tech_writer"),
    ("ux-designer", "ux_designer"),
    ("orchestrator", "project_manager"),
    ("orc", "project_manager"),
    ("planner", "project_manager"),
    ("analyst", "product_owner"),
    ("triager", "product_owner"),
    ("researcher", "product_owner"),
];

/// The canonical SaaS wire roles.
pub fn wire_roles() -> Vec<&'static str> {
    KNOWN_WIRE_ROLES.to_vec()
}

/// The SaaS wire role for a Desktop role name (or a wire role itself).
pub fn wire_role(role: &str) -> Option<&'static str> {
    let role = role.trim();
    if let Some(r) = KNOWN_WIRE_ROLES.iter().find(|r| **r == role) {
        return Some(r);
    }
    WIRE_ROLES
        .iter()
        .find(|(from, _)| *from == role)
        .map(|(_, to)| *to)
        .filter(|to| KNOWN_WIRE_ROLES.contains(to))
}

/// The `prompts` key of a role+action entry.
pub fn key(role: &str, action: &str) -> String {
    format!("roles/{role}/{action}")
}

/// Parses a `roles/<role>/<action>` key back into `(role, action)`.
pub fn parse_key(k: &str) -> Option<(&str, &str)> {
    let mut parts = k.split('/');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("roles"), Some(r), Some(a), None) if valid_name(r) && valid_name(a) => Some((r, a)),
        _ => None,
    }
}

/// Whether `s` is a valid wire role or action name (keeps keys and file paths plain).
pub fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && !s.starts_with('-')
}

/// Where a resolved prompt came from, in Settings terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Builtin,
    User,
    Project,
}

/// The runtime-config path of a project override (`prompts.roles/<role>/<action>`).
pub fn runtime_path(role: &str, action: &str) -> String {
    format!("prompts.{}", key(role, action))
}

/// The three Tamma-owned prompt layers, each `key → raw text` (front matter included).
#[derive(Debug, Clone, Default)]
pub struct Layers {
    /// Tamma's own per-project overrides (runtime rows for the project; never repository files).
    pub project: BTreeMap<String, String>,
    /// `~/.tamma/templates/prompts/roles/…`.
    pub user: BTreeMap<String, String>,
    /// Verified prompts downloaded from the R2 store (empty until downloaded; no vendored fallback).
    pub builtin: BTreeMap<String, String>,
}

fn body_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        other => other["body"].as_str().map(str::to_owned),
    }
}

/// Role prompt keys only (`roles/<role>/<action>`, not the generic `roles/<role>`).
fn is_role_action_key(k: &str) -> bool {
    parse_key(k).is_some()
}

impl Layers {
    /// Loads the user layer from `global_dir`, the project layer from the project's runtime rows
    /// (`runtime`, Tamma's own state), and the base layer from `store_prompts` (verified prompts
    /// downloaded from the R2 store). Pass no runtime rows when there is no project.
    pub fn load(
        global_dir: Option<&Path>,
        runtime: &[(String, Value)],
        store_prompts: BTreeMap<String, String>,
    ) -> Self {
        let builtin = store_prompts
            .into_iter()
            .filter(|(k, _)| is_role_action_key(k))
            .collect();
        let user = global_dir
            .map(|dir| super::load_dir(Layer::Global, dir).doc["prompts"].clone())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|(k, _)| is_role_action_key(k))
            .filter_map(|(k, v)| body_of(&v).map(|b| (k, b)))
            .collect();
        // Replay the rows in order (a later row wins), like the local layer does.
        let mut doc = json!({});
        for (path, value) in runtime {
            if path == "prompts" || path.starts_with("prompts.") {
                let _ = super::set_path(&mut doc, path, value.clone());
            }
        }
        let project = doc["prompts"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|(k, _)| is_role_action_key(k))
            .filter_map(|(k, v)| body_of(&v).map(|b| (k, b)))
            .collect();
        Layers {
            project,
            user,
            builtin,
        }
    }

    /// The highest layer holding `key`, and its text.
    fn winning(&self, key: &str) -> Option<(Source, String)> {
        [
            (Source::Project, &self.project),
            (Source::User, &self.user),
            (Source::Builtin, &self.builtin),
        ]
        .into_iter()
        .find_map(|(source, layer)| layer.get(key).map(|b| (source, b.clone())))
    }

    /// The highest local override (project → user only, excluding the R2 store base) for `key`.
    pub fn winning_override(&self, key: &str) -> Option<String> {
        self.project
            .get(key)
            .or_else(|| self.user.get(key))
            .cloned()
    }
}

/// Front matter fields the prompt store uses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FrontMatter {
    pub variables: Vec<String>,
    #[serde(rename = "enableTools", skip_serializing_if = "Option::is_none")]
    pub enable_tools: Option<bool>,
    #[serde(rename = "maxTokens", skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
}

/// Splits `---` front matter from a prompt body.
pub fn split_front_matter(raw: &str) -> (FrontMatter, &str) {
    let Some(rest) = raw.strip_prefix("---") else {
        return (FrontMatter::default(), raw);
    };
    let Some(end) = rest.find("\n---") else {
        return (FrontMatter::default(), raw);
    };
    let after = &rest[end + 4..];
    let body = after.strip_prefix('\n').unwrap_or(after);
    let meta: Value = serde_yaml_ng::from_str(&rest[..end]).unwrap_or(Value::Null);
    let variables = match &meta["variables"] {
        Value::String(s) => s
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect(),
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    (
        FrontMatter {
            variables,
            enable_tools: meta["enableTools"].as_bool(),
            max_tokens: meta["maxTokens"].as_u64(),
            version: meta["version"].as_u64(),
        },
        body,
    )
}

/// One resolved role+action prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RolePrompt {
    pub role: String,
    pub action: String,
    /// The key that answered (`…/<action>` or `…/_system`).
    pub key: String,
    pub source: Source,
    /// The role's `_system` prompt answered because no layer has the action.
    pub system_fallback: bool,
    /// The full stored text, front matter included.
    pub raw: String,
    pub front_matter: FrontMatter,
    pub digest: String,
}

impl RolePrompt {
    /// The template without front matter.
    pub fn template(&self) -> &str {
        split_front_matter(&self.raw).1
    }
}

/// Resolution or rendering failure (never silently replaced by another prompt or raw text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptError {
    /// No layer has the action, and none has the role's `_system` prompt.
    NotFound {
        role: String,
        action: String,
        store_empty: bool,
    },
    /// The prompt that answered does not render (malformed `{{…}}`).
    Template { key: String, message: String },
}

impl std::fmt::Display for PromptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PromptError::NotFound {
                role,
                action,
                store_empty: true,
            } => write!(
                f,
                "no prompt for role `{role}` action `{action}`: Tamma's prompt store has not been downloaded yet; go online once so Tamma can download its prompts"
            ),
            PromptError::NotFound {
                role,
                action,
                store_empty: false,
            } => write!(
                f,
                "no prompt for role `{role}` action `{action}`: neither this project's override, your prompts, the prompt store action nor the role's _system prompt has one"
            ),
            PromptError::Template { key, message } => {
                write!(f, "prompt `{key}` does not render: {message}")
            }
        }
    }
}

impl std::error::Error for PromptError {}

/// Resolves a role+action prompt through the Tamma-owned layers. `role` may be a Desktop role.
pub fn resolve(l: &Layers, role: &str, action: &str) -> Result<RolePrompt, PromptError> {
    let store_empty = l.builtin.is_empty();
    let not_found = || PromptError::NotFound {
        role: role.to_owned(),
        action: action.to_owned(),
        store_empty,
    };
    let wire = wire_role(role).ok_or_else(not_found)?;
    if !valid_name(action) {
        return Err(not_found());
    }
    let action_key = key(wire, action);
    let (k, (source, raw), system_fallback) = match l.winning(&action_key) {
        Some(hit) => (action_key, hit, false),
        None => {
            // Only an action no layer has falls back to the role's `_system` prompt.
            let system_key = key(wire, SYSTEM_ACTION);
            let hit = l.winning(&system_key).ok_or_else(not_found)?;
            (system_key, hit, action != SYSTEM_ACTION)
        }
    };
    let (front_matter, _) = split_front_matter(&raw);
    Ok(RolePrompt {
        role: wire.to_owned(),
        action: action.to_owned(),
        key: k,
        source,
        system_fallback,
        digest: super::sha256_hex(raw.as_bytes()),
        raw,
        front_matter,
    })
}

/// What an input Desktop carries in its own step contract renders as.
pub const IN_CONTRACT: &str = tamma_workflows::stage_prompts::IN_CONTRACT;

/// Inputs the stored cells declare that no Desktop step contract carries.
pub const NOT_IN_CONTRACT: &[&str] = tamma_workflows::stage_prompts::NOT_IN_CONTRACT;

/// Renders one template (front matter stripped) with what Desktop knows: the role and a
/// conventions line. Malformed placeholders are an error.
pub fn render_template(raw: &str, wire_role: &str) -> Result<String, String> {
    tamma_workflows::stage_prompts::render_prompt_template(raw, wire_role)
}

/// Renders `{{name}}` placeholders with block-closer neutralization.
pub fn render_sent(template: &str, sent: &Map<String, Value>) -> Result<String, String> {
    let mut vars = Map::new();
    for name in super::placeholders(template)? {
        let value = match sent.get(&name) {
            Some(Value::String(s)) => neutralise_block_closers(s),
            Some(Value::Null) | None => String::new(),
            Some(other) => neutralise_block_closers(&other.to_string()),
        };
        vars.insert(name, Value::String(value));
    }
    super::render(template, &vars)
}

/// Neutralises `[ /name ]` block closers.
pub fn neutralise_block_closers(value: &str) -> String {
    tamma_workflows::stage_prompts::neutralise_block_closers(value)
}

/// The text a Desktop turn receives: the role's `_system` prompt, then the action template,
/// both rendered the same way (with any `## Standalone input and reply` section cut).
pub fn render(l: &Layers, role: &str, action: &str) -> Result<String, PromptError> {
    let p = resolve(l, role, action)?;
    let rendered = |key: &str, raw: &str| {
        let cut = tamma_workflows::stage_prompts::cut_standalone_section(raw);
        render_template(&cut, &p.role).map_err(|message| PromptError::Template {
            key: key.to_owned(),
            message,
        })
    };
    let action_text = rendered(&p.key, &p.raw)?;
    let system = if p.system_fallback || p.action == SYSTEM_ACTION {
        None
    } else {
        let system_key = key(&p.role, SYSTEM_ACTION);
        match l.winning(&system_key) {
            Some((_, raw)) => Some(rendered(&system_key, &raw)?),
            None => None,
        }
    };
    Ok(match system {
        Some(system) => format!("{}\n\n{}", system.trim(), action_text.trim()),
        None => action_text.trim().to_owned(),
    })
}

/// One resolved entry for the Settings → Automation → Prompts list: everything the list shows,
/// and never a prompt's text, so a list's size does not grow with the prompts' size. The text
/// comes one prompt at a time from [`detail`].
// #1105 adds why a stage fell back to another prompt; that field belongs here.
pub fn summary(l: &Layers, role: &str, action: &str) -> Option<Value> {
    let p = resolve(l, role, action).ok()?;
    if p.system_fallback {
        return None;
    }
    Some(summary_of(l, &p))
}

fn summary_of(l: &Layers, p: &RolePrompt) -> Value {
    json!({
        "role": p.role,
        "action": p.action,
        "key": p.key,
        "source": p.source,
        // The variables a prompt names are only in its text, so they come with `detail`.
        "front_matter": FrontMatter {
            variables: Vec::new(),
            ..p.front_matter.clone()
        },
        "digest": p.digest,
        "size": p.raw.len(),
        "user_override": l.user.contains_key(&p.key),
        "project_override": l.project.contains_key(&p.key),
        "stages": stages_of(&p.role, &p.action),
    })
}

/// One resolved entry with its text (`body`, front matter included), the store's text
/// (`builtin_body`) and the variables it names, for the prompt editor.
pub fn detail(l: &Layers, role: &str, action: &str) -> Option<Value> {
    let p = resolve(l, role, action).ok()?;
    if p.system_fallback {
        return None;
    }
    let mut entry = summary_of(l, &p);
    entry["front_matter"] = json!(p.front_matter);
    entry["builtin_body"] = json!(l.builtin.get(&p.key).cloned().unwrap_or_default());
    entry["body"] = json!(p.raw);
    Some(entry)
}

/// One page of the list: the entries after the key `after` (from the start with none), in key
/// order, while their JSON fits in `budget` bytes, and the key to pass as `after` for the next
/// page (`None` on the last). A page always holds at least one entry, so paging always ends.
pub fn list_page(l: &Layers, after: Option<&str>, budget: usize) -> (Vec<Value>, Option<String>) {
    let mut keys: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for k in l
        .builtin
        .keys()
        .chain(l.user.keys())
        .chain(l.project.keys())
    {
        keys.insert(k.as_str());
    }
    let mut page = Vec::new();
    let (mut used, mut last) = (0, None);
    for k in keys.into_iter().filter(|k| after.is_none_or(|a| *k > a)) {
        let Some(entry) = parse_key(k).and_then(|(role, action)| summary(l, role, action)) else {
            continue;
        };
        // The entry and the comma before it.
        let size = entry.to_string().len() + 1;
        if used + size > budget && last.is_some() {
            return (page, last.map(str::to_owned));
        }
        used += size;
        last = Some(k);
        page.push(entry);
    }
    (page, None)
}

/// The stages that use a role+action (shown next to the prompt).
fn stages_of(role: &str, action: &str) -> Vec<&'static str> {
    tamma_workflows::role_prompts::STAGE_PROMPTS
        .iter()
        .filter(|s| s.role == role && s.action == action)
        .map(|s| s.stage)
        .collect()
}

/// The user-layer folder for a role's overrides, relative to the user config folder.
pub fn user_dir_rel(role: &str) -> PathBuf {
    Path::new("templates")
        .join("prompts")
        .join("roles")
        .join(role)
}

/// The user-layer file name for an action's override, inside [`user_dir_rel`].
pub fn user_file_name(action: &str) -> String {
    format!("{action}.md")
}

#[cfg(test)]
mod wire_role_list_tests {
    /// The test seeding helper in `tamma-workflows` lists the same wire roles.
    #[test]
    fn the_test_seeding_helper_lists_the_same_wire_roles() {
        assert_eq!(
            tamma_workflows::role_prompts::testing::WIRE_ROLES,
            super::KNOWN_WIRE_ROLES
        );
    }
}
