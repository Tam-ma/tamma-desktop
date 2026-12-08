//! The SaaS role+action prompt store (vendored from Tam-ma/tamma, pinned by
//! `prompts/saas-prompts.lock`) and its resolution.
//!
//! Each entry is keyed `roles/<wire role>/<action>`, plus `roles/<wire role>/_system`. Role
//! prompts are agent instructions, so they resolve **only from Tamma-owned layers**; a file a
//! cloned repository commits (`<repo>/.tamma/templates/…` or `<repo>/.tamma/local.toml`) is never
//! read. A role+action request resolves in this order:
//! 1. the project layer: Tamma's own per-project override (runtime config rows in Tamma's
//!    state, keyed by project, written by Desktop);
//! 2. the user layer (`~/.tamma/templates/prompts/roles/<role>/<action>.md`);
//! 3. the built-in role+action file;
//! 4. the role's `_system` prompt (through the same three layers);
//! 5. otherwise an error. The generic `roles/<desktop role>` prompt never answers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Map, Value};

use super::Layer;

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
    let mut parts = k.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("roles"), Some(r), Some(a), None) if valid_name(r) && valid_name(a)
    )
}

impl Layers {
    /// Loads the user layer from `global_dir` and the project layer from the project's runtime
    /// rows (`runtime`, Tamma's own state). Pass no runtime rows when there is no project.
    pub fn load(global_dir: Option<&Path>, runtime: &[(String, Value)]) -> Self {
        let builtin = SAAS_PROMPTS
            .iter()
            .map(|(r, a, body)| (key(r, a), (*body).to_owned()))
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
    NotFound { role: String, action: String },
    /// The prompt that answered does not render (malformed `{{…}}`).
    Template { key: String, message: String },
}

impl std::fmt::Display for PromptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PromptError::NotFound { role, action } => write!(
                f,
                "no prompt for role `{role}` action `{action}`: neither this project's override, your prompts, the built-in action nor the role's _system prompt has one"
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
    let not_found = || PromptError::NotFound {
        role: role.to_owned(),
        action: action.to_owned(),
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
pub const IN_CONTRACT: &str = "(provided in Tamma's step contract below)";

/// Inputs the SaaS cells declare that no Desktop step contract carries (Desktop runs in the
/// checkout and does not number its attempts in the prompt). They are not sent, so they render
/// as empty text, which the role's `_system` prompt reads as "not supplied".
pub const NOT_IN_CONTRACT: &[&str] = &[
    "repository",
    "branch",
    "branchName",
    "attemptNumber",
    "contextIds",
];

/// Renders one template (front matter stripped) with what Desktop knows: the role and a
/// conventions line. Inputs Desktop passes in its own contract (plan, issue, diff, …) render as
/// a pointer to that contract; the inputs in [`NOT_IN_CONTRACT`] are not sent and render empty.
/// Malformed placeholders are an error.
pub fn render_template(raw: &str, wire_role: &str) -> Result<String, String> {
    let template = split_front_matter(raw).1;
    let mut sent = Map::new();
    sent.insert("role".into(), json!(wire_role.replace('_', " ")));
    sent.insert(
        "conventions".into(),
        json!("Follow the repository's own conventions (AGENTS.md, CLAUDE.md and existing code)."),
    );
    for name in super::placeholders(template)? {
        if !NOT_IN_CONTRACT.contains(&name.as_str()) {
            sent.entry(name).or_insert_with(|| json!(IN_CONTRACT));
        }
    }
    render_sent(template, &sent)
}

/// Renders `{{name}}` placeholders the way the SaaS prompt store does since its December 2026
/// audit: a variable that was sent renders its value, and one that was not sent renders as
/// empty text, never as a literal `{{name}}`. Inputs sit in `[name] … [/name]` blocks, so a
/// value cannot close a block early: any `[/name]` inside it is written `[\/name]`.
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

/// A block closer — `[`, `/`, a name (letters, digits, `_` or `-`) and `]`, with optional
/// spaces or tabs around the `/` and the name, as in `[/name]`, `[ /name]`, `[/ name]` or
/// `[/name ]` — gets a `\` before its `/`, so `[/name]` becomes `[\/name]`. Every other
/// character is kept: `[/]`, `[/a b]` and `a[/b` are not closers.
pub fn neutralise_block_closers(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last = 0;
    for (at, _) in value.match_indices('[') {
        if at < last {
            continue;
        }
        if let Some((slash, end)) = block_closer_at(value.as_bytes(), at) {
            out.push_str(&value[last..slash]);
            out.push('\\');
            out.push_str(&value[slash..end]);
            last = end;
        }
    }
    out.push_str(&value[last..]);
    out
}

/// For a block closer starting at the `[` at `at`: the index of its `/` and the index just
/// past its `]`.
fn block_closer_at(b: &[u8], at: usize) -> Option<(usize, usize)> {
    let blank = |i: usize| {
        let mut i = i;
        while matches!(b.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        i
    };
    let slash = blank(at + 1);
    if b.get(slash) != Some(&b'/') {
        return None;
    }
    let name = blank(slash + 1);
    let mut name_end = name;
    while b
        .get(name_end)
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
    {
        name_end += 1;
    }
    if name_end == name {
        return None;
    }
    let close = blank(name_end);
    (b.get(close) == Some(&b']')).then_some((slash, close + 1))
}

/// The text a Desktop turn receives: the role's `_system` prompt, then the action template,
/// both rendered the same way.
pub fn render(l: &Layers, role: &str, action: &str) -> Result<String, PromptError> {
    let p = resolve(l, role, action)?;
    let rendered = |key: &str, raw: &str| {
        render_template(raw, &p.role).map_err(|message| PromptError::Template {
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

/// One resolved entry for Settings → Automation → Prompts.
pub fn entry(l: &Layers, role: &str, action: &str) -> Option<Value> {
    let p = resolve(l, role, action).ok()?;
    if p.system_fallback {
        return None;
    }
    Some(json!({
        "role": p.role,
        "action": p.action,
        "key": p.key,
        "source": p.source,
        "front_matter": p.front_matter,
        "body": p.raw,
        "digest": p.digest,
        "builtin_body": l.builtin.get(&p.key).cloned().unwrap_or_default(),
        "user_override": l.user.contains_key(&p.key),
        "project_override": l.project.contains_key(&p.key),
        "stages": stages_of(&p.role, &p.action),
    }))
}

/// Every vendored role+action, resolved.
pub fn list(l: &Layers) -> Vec<Value> {
    SAAS_PROMPTS
        .iter()
        .filter_map(|(role, action, _)| entry(l, role, action))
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
