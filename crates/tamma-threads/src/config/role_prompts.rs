//! The SaaS role+action prompt store (vendored from Tam-ma/tamma, pinned by
//! `prompts/saas-prompts.lock`) and its resolution through the config layers.
//!
//! Each entry lives in the `prompts` section under `roles/<wire role>/<action>`, plus
//! `roles/<wire role>/_system`. A role+action request resolves in this order:
//! 1. the project layer (`<repo>/.tamma/local.toml`, then `<repo>/.tamma/templates/prompts/…`);
//! 2. the user layer (`~/.tamma/templates/prompts/…`);
//! 3. the built-in role+action file;
//! 4. the role's `_system` prompt (built in; overridable the same way);
//! 5. otherwise an error. The generic `roles/<desktop role>` prompt never answers.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Map, Value};

use super::{Layer, Resolved};

include!(concat!(env!("OUT_DIR"), "/saas_prompts.rs"));

/// The action name of a role's system prompt.
pub const SYSTEM_ACTION: &str = "_system";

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

/// The wire roles that have a vendored prompt folder.
pub fn wire_roles() -> Vec<&'static str> {
    let mut out: Vec<&str> = SAAS_PROMPTS.iter().map(|(r, _, _)| *r).collect();
    out.dedup();
    out
}

/// The SaaS wire role for a Desktop role name (or a wire role itself).
pub fn wire_role(role: &str) -> Option<&'static str> {
    let role = role.trim();
    let roles = wire_roles();
    if let Some(r) = roles.iter().find(|r| **r == role) {
        return Some(r);
    }
    WIRE_ROLES
        .iter()
        .find(|(from, _)| *from == role)
        .map(|(_, to)| *to)
        .filter(|to| roles.contains(to))
}

/// The `prompts` key of a role+action entry.
pub fn key(role: &str, action: &str) -> String {
    format!("roles/{role}/{action}")
}

/// Whether `s` is a valid wire role or action name (keeps keys and file paths plain).
pub fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && !s.starts_with('-')
}

/// Built-in `prompts` section entries for the vendored store.
pub(crate) fn builtin_entries() -> impl Iterator<Item = (String, &'static str)> {
    SAAS_PROMPTS
        .iter()
        .map(|(role, action, body)| (key(role, action), *body))
}

/// Where a resolved prompt came from, in Settings terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Builtin,
    User,
    Project,
}

impl Source {
    fn of(layer: Layer) -> Self {
        match layer {
            Layer::Builtin => Source::Builtin,
            Layer::Global => Source::User,
            Layer::Repo | Layer::Local => Source::Project,
        }
    }
}

/// Front matter fields the SaaS store uses.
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
    /// The `prompts` key that answered (`…/<action>` or `…/_system`).
    pub key: String,
    pub source: Source,
    /// The config layer that answered (`builtin`, `global`, `repo`, `local`).
    pub layer: &'static str,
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

/// Resolution failure (never silently replaced by a generic prompt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotFound {
    pub role: String,
    pub action: String,
}

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no prompt for role `{}` action `{}`: neither the project, the user layer, the built-in action nor the role's _system prompt has one",
            self.role, self.action
        )
    }
}

impl std::error::Error for NotFound {}

/// The highest layer holding `key` in the `prompts` section, and its body.
fn winning(r: &Resolved, key: &str) -> Option<(Layer, String)> {
    r.layers.iter().rev().find_map(|l| {
        l.doc["prompts"][key]["body"]
            .as_str()
            .map(|body| (l.layer, body.to_owned()))
    })
}

/// Resolves a role+action prompt through the layers. `role` may be a Desktop role.
pub fn resolve(r: &Resolved, role: &str, action: &str) -> Result<RolePrompt, NotFound> {
    let not_found = || NotFound {
        role: role.to_owned(),
        action: action.to_owned(),
    };
    let wire = wire_role(role).ok_or_else(not_found)?;
    if !valid_name(action) {
        return Err(not_found());
    }
    let action_key = key(wire, action);
    let (k, (layer, raw), system_fallback) = match winning(r, &action_key) {
        Some(hit) => (action_key, hit, false),
        None => {
            // Only an action no layer has falls back to the role's `_system` prompt (which an
            // override may replace like any other entry).
            let system_key = key(wire, SYSTEM_ACTION);
            let hit = winning(r, &system_key).ok_or_else(not_found)?;
            (system_key, hit, action != SYSTEM_ACTION)
        }
    };
    let (front_matter, _) = split_front_matter(&raw);
    Ok(RolePrompt {
        role: wire.to_owned(),
        action: action.to_owned(),
        key: k,
        source: Source::of(layer),
        layer: layer.wire(),
        system_fallback,
        digest: super::sha256_hex(raw.as_bytes()),
        raw,
        front_matter,
    })
}

/// The role's system prompt body (front matter stripped), through the same layers.
fn system_body(r: &Resolved, wire: &str) -> Option<String> {
    winning(r, &key(wire, SYSTEM_ACTION)).map(|(_, raw)| split_front_matter(&raw).1.to_owned())
}

/// The text a Desktop turn receives: the role's `_system` prompt, then the action template
/// rendered with what Desktop knows. Inputs Desktop passes in its own contract (plan, issue,
/// diff, …) render as a pointer to that contract.
pub fn render(r: &Resolved, role: &str, action: &str) -> Result<String, NotFound> {
    let p = resolve(r, role, action)?;
    let mut vars = Map::new();
    vars.insert("role".into(), json!(p.role.replace('_', " ")));
    vars.insert(
        "conventions".into(),
        json!("Follow the repository's own conventions (AGENTS.md, CLAUDE.md and existing code)."),
    );
    let template = p.template();
    for name in super::placeholders(template).unwrap_or_default() {
        vars.entry(name)
            .or_insert_with(|| json!("(provided in Tamma's step contract below)"));
    }
    let action_text = super::render(template, &vars).unwrap_or_else(|_| template.to_owned());
    let system = if p.system_fallback || p.action == SYSTEM_ACTION {
        None
    } else {
        system_body(r, &p.role)
    };
    Ok(match system {
        Some(system) => format!("{}\n\n{}", system.trim_end(), action_text.trim()),
        None => action_text.trim().to_owned(),
    })
}

/// Every vendored role+action, resolved, for Settings → Agents → Prompts.
pub fn list(r: &Resolved) -> Vec<Value> {
    SAAS_PROMPTS
        .iter()
        .filter_map(|(role, action, _)| resolve(r, role, action).ok())
        .map(|p| {
            let builtin = r
                .layers
                .iter()
                .find(|l| l.layer == Layer::Builtin)
                .and_then(|l| l.doc["prompts"][&p.key]["body"].as_str())
                .unwrap_or_default();
            let user_override = r
                .layers
                .iter()
                .any(|l| l.layer == Layer::Global && l.doc["prompts"].get(&p.key).is_some());
            json!({
                "role": p.role,
                "action": p.action,
                "key": p.key,
                "source": p.source,
                "layer": p.layer,
                "front_matter": p.front_matter,
                "body": p.raw,
                "digest": p.digest,
                "builtin_body": builtin,
                "user_override": user_override,
                "stages": stages_of(&p.role, &p.action),
            })
        })
        .collect()
}

/// The stages that use a role+action (shown next to the prompt).
fn stages_of(role: &str, action: &str) -> Vec<&'static str> {
    tamma_workflows::role_prompts::STAGE_PROMPTS
        .iter()
        .filter(|s| s.role == role && s.action == action)
        .map(|s| s.stage)
        .collect()
}

/// The user-layer file for a role+action override.
pub fn user_file(global_dir: &Path, role: &str, action: &str) -> PathBuf {
    global_dir
        .join("templates")
        .join("prompts")
        .join("roles")
        .join(role)
        .join(format!("{action}.md"))
}
