//! The 4-layer local Tamma config catalog (Story D9-3).
//!
//! Layers resolve lowest → highest:
//! 1. **builtin** — compiled into `tammad` ([`builtin`]);
//! 2. **global** — `~/.tamma/` (the daemon's `TAMMA_HOME`);
//! 3. **repo** — `<repo>/.tamma/` plus `AGENTS.md` / `CLAUDE.md` convention adapters;
//! 4. **local** — `<repo>/.tamma/local.toml`, then per-daemon runtime overrides (runtime
//!    outranks `local.toml` within layer four).
//!
//! Merge rules: maps merge by key; lists replace atomically; assets (prompts, templates,
//! workflows, conventions, skills) shadow by id. Governance floors compose monotonically —
//! `always_escalate` / `denied_actions` / role `denied_tools` are unions, `min_autonomy` can only
//! rise, and agent CI-runner dispatch can never be enabled (ADR-D7). Every resolved leaf carries
//! the layer it came from ([`Resolved::provenance`]).

pub mod builtin;
pub(crate) mod commands;
pub mod role_prompts;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tamma_workflows::documents::DocumentTypeKey;

/// Config sections in resolution order.
pub const SECTIONS: &[&str] = &[
    "project",
    "remote",
    "config",
    "agents",
    "providers",
    "chains",
    "governance",
    "connectors",
    "decisions",
    "mcp",
    "roles",
    "prompts",
    "documents",
    "forge",
    "conventions",
    "skills",
];

/// Sections whose entries shadow by id instead of merging field by field.
pub const ASSET_SECTIONS: &[&str] = &["prompts", "documents", "forge", "conventions", "skills"];

/// Section → single-file name for the structured sections.
const FILES: &[(&str, &str)] = &[
    ("config", "config.toml"),
    ("providers", "providers.toml"),
    ("chains", "chains.toml"),
    ("governance", "governance.toml"),
    ("connectors", "connectors.toml"),
    ("decisions", "decisions.toml"),
    ("mcp", "mcp.toml"),
];

/// Bounded discovery.
const MAX_FILES_PER_LAYER: usize = 512;
const MAX_FILE_BYTES: u64 = 256 * 1024;

/// One configuration layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    Builtin,
    Global,
    Repo,
    Local,
}

impl Layer {
    pub fn wire(self) -> &'static str {
        match self {
            Layer::Builtin => "builtin",
            Layer::Global => "global",
            Layer::Repo => "repo",
            Layer::Local => "local",
        }
    }
}

/// A text asset (prompt, template, convention) with its content digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub body: String,
    pub digest: String,
}

impl Asset {
    pub fn new(body: String) -> Self {
        let digest = sha256_hex(body.as_bytes());
        Asset { body, digest }
    }

    pub fn to_value(&self) -> Value {
        json!({"body": self.body, "digest": self.digest})
    }
}

/// A validation finding. Never carries file contents beyond the offending key path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: &'static str,
    pub code: &'static str,
    pub path: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

impl Diagnostic {
    pub fn error(code: &'static str, path: impl Into<String>, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: "error",
            code,
            path: path.into(),
            message: message.into(),
            layer: None,
            file: None,
            line: None,
        }
    }

    pub fn warning(
        code: &'static str,
        path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Diagnostic {
            severity: "warning",
            ..Self::error(code, path, message)
        }
    }

    fn in_layer(mut self, layer: Layer) -> Self {
        self.layer = Some(layer.wire());
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == "error"
    }
}

/// A source file contributing to a layer (relative to the layer root).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Source {
    pub file: String,
    pub digest: String,
}

/// One loaded layer.
#[derive(Debug, Clone, Serialize)]
pub struct LayerDoc {
    pub layer: Layer,
    pub doc: Value,
    pub sources: Vec<Source>,
    pub diagnostics: Vec<Diagnostic>,
}

impl LayerDoc {
    fn empty(layer: Layer) -> Self {
        LayerDoc {
            layer,
            doc: json!({}),
            sources: Vec::new(),
            diagnostics: Vec::new(),
        }
    }
}

/// What to resolve.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    /// `~/.tamma` (the global layer root).
    pub global_dir: Option<PathBuf>,
    /// The repository root (its `.tamma/` is the repo layer; `local.toml` is layer four).
    pub repo_root: Option<PathBuf>,
    /// A candidate `local.toml` document replacing the on-disk file (validation before save).
    pub local_candidate: Option<Value>,
    /// Runtime overrides (dot path → value), applied after `local.toml`.
    pub runtime: Vec<(String, Value)>,
}

/// The effective merged config.
#[derive(Debug, Clone, Serialize)]
pub struct Resolved {
    pub value: Value,
    /// Dot path → winning layer.
    pub provenance: BTreeMap<String, &'static str>,
    pub digest: String,
    pub layers: Vec<LayerDoc>,
    pub diagnostics: Vec<Diagnostic>,
}

impl Resolved {
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }

    pub fn errors(&self) -> Vec<&Diagnostic> {
        self.diagnostics.iter().filter(|d| d.is_error()).collect()
    }

    /// The canonical role id for `id` (direct or via a legacy alias).
    pub fn role_id(&self, id: &str) -> Option<String> {
        if self.value["roles"].get(id).is_some() {
            return Some(id.to_owned());
        }
        self.value["config"]["aliases"]
            .get(id)
            .and_then(Value::as_str)
            .filter(|to| self.value["roles"].get(*to).is_some())
            .map(str::to_owned)
    }

    pub fn role(&self, id: &str) -> Option<&Value> {
        let id = self.role_id(id)?;
        self.value["roles"].get(&id)
    }

    pub fn max_depth(&self) -> u32 {
        self.value["config"]["max_depth"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(4)
    }

    pub fn autonomy(&self) -> u8 {
        self.value["config"]["autonomy"]
            .as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(75)
    }

    /// The governance ceiling for autonomy (100 when unset).
    pub fn max_autonomy(&self) -> u8 {
        self.value["governance"]["max_autonomy"]
            .as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(100)
    }

    pub fn min_autonomy(&self) -> u8 {
        self.value["governance"]["min_autonomy"]
            .as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(0)
    }

    /// Live governance for a set of action keys: `denied` beats `human` beats `automated`.
    pub fn governance_decision(&self, keys: &[String]) -> (&'static str, Vec<String>) {
        let list = |k: &str| -> Vec<String> {
            self.value["governance"][k]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let denied = list("denied_actions");
        let escalate = list("always_escalate");
        let hit_denied: Vec<String> = keys
            .iter()
            .filter(|k| denied.contains(k))
            .cloned()
            .collect();
        if !hit_denied.is_empty() {
            return ("denied", hit_denied);
        }
        let hit: Vec<String> = keys
            .iter()
            .filter(|k| escalate.contains(k))
            .cloned()
            .collect();
        if hit.is_empty() {
            ("automated", Vec::new())
        } else {
            ("human", hit)
        }
    }

    /// The desktop `StudioConfig` projection (`CONFIG.CHANGE.APPLIED.config`).
    pub fn studio(&self) -> Value {
        let mut s = self.value["config"]["studio"].clone();
        if !s.is_object() {
            s = builtin::studio_default();
        }
        if let Some(o) = s.as_object_mut() {
            o.insert("autonomy".into(), json!(self.autonomy()));
        }
        s
    }

    /// The value at `path` plus its provenance (leaf or the nearest recorded ancestor /
    /// descendants for subtrees).
    pub fn provenance_of(&self, path: &str) -> Value {
        let value = get_path(&self.value, path).cloned();
        let mut leaves = Map::new();
        for (p, layer) in &self.provenance {
            if p == path || p.starts_with(&format!("{path}.")) {
                leaves.insert(p.clone(), json!(layer));
            }
        }
        if leaves.is_empty() {
            let mut cur = path.to_owned();
            while let Some((parent, _)) = cur.rsplit_once('.') {
                if let Some(l) = self.provenance.get(parent) {
                    leaves.insert(parent.to_owned(), json!(l));
                    break;
                }
                cur = parent.to_owned();
            }
        }
        let mut chain = Vec::new();
        for l in &self.layers {
            if let Some(v) = get_path(&l.doc, path) {
                chain.push(json!({"layer": l.layer.wire(), "value": redact_assets(v)}));
            }
        }
        json!({
            "path": path,
            "found": value.is_some(),
            "value": value.as_ref().map(redact_assets),
            "winning_layer": self.provenance.get(path).copied().or_else(|| leaves.values().next().and_then(Value::as_str).and_then(layer_static)),
            "leaves": leaves,
            "chain": chain,
        })
    }
}

fn layer_static(s: &str) -> Option<&'static str> {
    [Layer::Builtin, Layer::Global, Layer::Repo, Layer::Local]
        .into_iter()
        .map(Layer::wire)
        .find(|w| *w == s)
}

/// Replaces asset bodies by their digest (provenance views stay small).
fn redact_assets(v: &Value) -> Value {
    match v {
        Value::Object(o) if o.contains_key("body") && o.contains_key("digest") => {
            json!({"digest": o["digest"], "bytes": o["body"].as_str().map_or(0, str::len)})
        }
        other => other.clone(),
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// ------------------------------------------------------------------ loading

fn file_digest(bytes: &[u8]) -> String {
    sha256_hex(bytes)[..16].to_owned()
}

/// Reads one file under `root` (refusing symlinks, oversize files and escapes).
fn read_bounded(root: &Path, path: &Path, diags: &mut Vec<Diagnostic>) -> Option<String> {
    let rel = rel_display(root, path);
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        diags.push(Diagnostic::warning(
            "CONFIG.SYMLINK_IGNORED",
            rel,
            "symbolic links are not followed in config layers",
        ));
        return None;
    }
    if !meta.is_file() {
        return None;
    }
    // A symlinked intermediate directory (e.g. `agents/` or `skills/<name>/`) must not lead
    // outside the layer root.
    let contained = match (std::fs::canonicalize(root), std::fs::canonicalize(path)) {
        (Ok(r), Ok(p)) => p.starts_with(&r),
        _ => false,
    };
    if !contained {
        diags.push(Diagnostic::warning(
            "CONFIG.PATH_ESCAPE",
            rel,
            "config files must live inside their layer directory (symlinked directories are not followed)",
        ));
        return None;
    }
    if meta.len() > MAX_FILE_BYTES {
        diags.push(Diagnostic::error(
            "CONFIG.FILE_TOO_LARGE",
            rel,
            format!("config files are limited to {MAX_FILE_BYTES} bytes"),
        ));
        return None;
    }
    match std::fs::read_to_string(path) {
        Ok(s) => Some(s),
        Err(_) => {
            diags.push(Diagnostic::error(
                "CONFIG.UNREADABLE",
                rel,
                "file is not readable UTF-8",
            ));
            None
        }
    }
}

fn rel_display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// 1-based line of a byte offset.
pub fn line_of(content: &str, offset: usize) -> usize {
    content
        .get(..offset.min(content.len()))
        .map_or(1, |s| s.matches('\n').count() + 1)
}

/// Parses TOML into JSON, reporting the line of a syntax error.
// Parse failures are rare, cold-path diagnostics; boxing them buys nothing.
#[allow(clippy::result_large_err)]
pub fn parse_toml(content: &str, file: &str) -> Result<Value, Diagnostic> {
    match toml::from_str::<toml::Table>(content) {
        // A parsed table has string keys and serde-compatible values; non-finite floats
        // become null, so the conversion cannot fail.
        Ok(t) => Ok(serde_json::to_value(t).expect("a parsed TOML table converts to JSON")),
        Err(e) => {
            let mut d = Diagnostic::error("CONFIG.PARSE_ERROR", file, e.message().to_owned());
            d.file = Some(file.to_owned());
            d.line = e.span().map(|s| line_of(content, s.start));
            Err(d)
        }
    }
}

/// Serializes a JSON object as TOML (Config Studio power mode).
///
/// TOML integers are signed 64-bit, so an unsigned value above `i64::MAX` is
/// refused here rather than written into a file [`parse_toml`] would reject.
pub fn to_toml(v: &Value) -> Result<String, String> {
    if let Some(n) = unrepresentable_integer(v) {
        return Err(format!(
            "integer {n} is out of range for TOML (maximum {})",
            i64::MAX
        ));
    }
    toml::to_string_pretty(v).map_err(|e| e.to_string())
}

/// The first number in `v` that is neither an `i64` nor a float.
fn unrepresentable_integer(v: &Value) -> Option<&serde_json::Number> {
    match v {
        Value::Number(n) if !n.is_i64() && !n.is_f64() => Some(n),
        Value::Array(items) => items.iter().find_map(unrepresentable_integer),
        Value::Object(map) => map.values().find_map(unrepresentable_integer),
        _ => None,
    }
}

fn collect_files(dir: &Path, exts: &[&str], recursive: bool, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if out.len() >= MAX_FILES_PER_LAYER {
            return;
        }
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() && recursive {
            collect_files(&p, exts, true, out);
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| exts.contains(&e))
        {
            out.push(p);
        }
    }
}

fn stem_key(base: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(base).unwrap_or(path);
    let s = rel.with_extension("").to_string_lossy().replace('\\', "/");
    s.trim_start_matches('/').to_owned()
}

/// Parses `---` YAML frontmatter (skills) into `(name, description)`.
fn frontmatter(body: &str) -> Value {
    let Some(rest) = body.strip_prefix("---") else {
        return json!({});
    };
    let Some(end) = rest.find("\n---") else {
        return json!({});
    };
    serde_yaml_ng::from_str::<Value>(&rest[..end])
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

/// Loads one directory layer (`~/.tamma` or `<repo>/.tamma`).
pub fn load_dir(layer: Layer, root: &Path) -> LayerDoc {
    let mut out = LayerDoc::empty(layer);
    // A repository cannot redirect its config layer elsewhere with a symlinked `.tamma`.
    if std::fs::symlink_metadata(root).is_ok_and(|m| m.file_type().is_symlink())
        && layer != Layer::Global
    {
        out.diagnostics.push(
            Diagnostic::warning(
                "CONFIG.SYMLINK_IGNORED",
                ".tamma",
                "a symlinked config layer directory is not followed",
            )
            .in_layer(layer),
        );
        return out;
    }
    if !root.is_dir() {
        return out;
    }
    let mut doc = Map::new();
    for (section, file) in FILES {
        let path = root.join(file);
        if let Some(content) = read_bounded(root, &path, &mut out.diagnostics) {
            out.sources.push(Source {
                file: (*file).to_owned(),
                digest: file_digest(content.as_bytes()),
            });
            match parse_toml(&content, file) {
                Ok(v) => {
                    doc.insert((*section).to_owned(), v);
                }
                Err(d) => out.diagnostics.push(d.in_layer(layer)),
            }
        }
    }

    // agents/<role>.toml
    let mut roles = Map::new();
    let mut files = Vec::new();
    collect_files(&root.join("agents"), &["toml"], false, &mut files);
    for p in files {
        let rel = rel_display(root, &p);
        let Some(content) = read_bounded(root, &p, &mut out.diagnostics) else {
            continue;
        };
        out.sources.push(Source {
            file: rel.clone(),
            digest: file_digest(content.as_bytes()),
        });
        let stem = stem_key(&root.join("agents"), &p);
        match parse_toml(&content, &rel) {
            Ok(mut v) => {
                let id = v["id"].as_str().map(str::to_owned).unwrap_or(stem.clone());
                if id != stem {
                    out.diagnostics.push(
                        Diagnostic::error(
                            "CONFIG.ROLE_ID_MISMATCH",
                            format!("roles.{stem}"),
                            format!("role file `{rel}` declares id `{id}`"),
                        )
                        .in_layer(layer),
                    );
                }
                if let Some(o) = v.as_object_mut() {
                    o.insert("id".into(), json!(stem));
                }
                roles.insert(stem, v);
            }
            Err(d) => out.diagnostics.push(d.in_layer(layer)),
        }
    }
    if !roles.is_empty() {
        doc.insert("roles".into(), Value::Object(roles));
    }

    // Text assets.
    for (section, sub, recursive) in [
        ("prompts", "templates/prompts", true),
        ("documents", "templates/documents", false),
        ("forge", "templates/forge", false),
        ("conventions", "conventions", true),
    ] {
        let base = root.join(sub);
        let mut files = Vec::new();
        collect_files(&base, &["md", "hbs", "tera", "txt"], recursive, &mut files);
        let mut map = Map::new();
        for p in files {
            let Some(content) = read_bounded(root, &p, &mut out.diagnostics) else {
                continue;
            };
            out.sources.push(Source {
                file: rel_display(root, &p),
                digest: file_digest(content.as_bytes()),
            });
            map.insert(stem_key(&base, &p), Asset::new(content).to_value());
        }
        if !map.is_empty() {
            doc.insert(section.into(), Value::Object(map));
        }
    }

    // skills/<name>/SKILL.md — metadata only (bodies load on authorized use).
    let mut skills = Map::new();
    if let Ok(rd) = std::fs::read_dir(root.join("skills")) {
        let mut dirs: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        dirs.sort();
        for d in dirs.into_iter().take(128) {
            let p = d.join("SKILL.md");
            let Some(content) = read_bounded(root, &p, &mut out.diagnostics) else {
                continue;
            };
            let name = d
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let fm = frontmatter(&content);
            skills.insert(
                name.clone(),
                json!({
                    "name": fm["name"].as_str().unwrap_or(&name),
                    "description": fm["description"].as_str().unwrap_or(""),
                    "file": rel_display(root, &p),
                    "digest": sha256_hex(content.as_bytes()),
                    "bytes": content.len(),
                }),
            );
        }
    }
    if !skills.is_empty() {
        doc.insert("skills".into(), Value::Object(skills));
    }
    out.doc = Value::Object(doc);
    out
}

/// `AGENTS.md` / `CLAUDE.md` convention adapters at the repository root.
fn repo_adapters(repo_root: &Path, out: &mut LayerDoc) {
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let p = repo_root.join(name);
        let Some(content) = read_bounded(repo_root, &p, &mut out.diagnostics) else {
            continue;
        };
        out.sources.push(Source {
            file: name.to_owned(),
            digest: file_digest(content.as_bytes()),
        });
        let key = format!("adapter/{}", name.trim_end_matches(".md"));
        if let Some(doc) = out.doc.as_object_mut() {
            let conv = doc
                .entry("conventions")
                .or_insert_with(|| json!({}))
                .as_object_mut();
            if let Some(conv) = conv {
                conv.insert(key, Asset::new(content).to_value());
            }
        }
    }
}

/// Loads `<repo>/.tamma/local.toml` (layer four, gitignored).
pub fn load_local(repo_root: &Path) -> LayerDoc {
    let mut out = LayerDoc::empty(Layer::Local);
    let path = local_path(repo_root);
    if let Some(content) = read_bounded(repo_root, &path, &mut out.diagnostics) {
        out.sources.push(Source {
            file: ".tamma/local.toml".into(),
            digest: file_digest(content.as_bytes()),
        });
        match parse_toml(&content, ".tamma/local.toml") {
            Ok(v) => out.doc = v,
            Err(d) => out.diagnostics.push(d.in_layer(Layer::Local)),
        }
    }
    out
}

/// `<repo>/.tamma`, the folder that holds `local.toml`.
pub fn local_dir(repo_root: &Path) -> PathBuf {
    repo_root.join(".tamma")
}

/// `<repo>/.tamma/local.toml`.
pub fn local_path(repo_root: &Path) -> PathBuf {
    local_dir(repo_root).join("local.toml")
}

// ------------------------------------------------------------------ merge

/// Keys whose lists compose as unions (governance floors).
fn is_union_path(path: &str) -> bool {
    matches!(
        path,
        "governance.always_escalate" | "governance.denied_actions"
    ) || (path.starts_with("roles.") && path.ends_with(".denied_tools"))
}

fn merge(
    dst: &mut Value,
    src: &Value,
    layer: Layer,
    path: &str,
    prov: &mut BTreeMap<String, &'static str>,
) {
    let is_asset_section = ASSET_SECTIONS.contains(&path);
    match (dst, src) {
        (Value::Object(d), Value::Object(s)) => {
            for (k, v) in s {
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if is_asset_section {
                    d.insert(k.clone(), v.clone());
                    prov.retain(|p, _| !(p == &child || p.starts_with(&format!("{child}."))));
                    prov.insert(child, layer.wire());
                    continue;
                }
                // Governance composes monotonically: an upper layer can never replace a
                // floor-bearing table or list with a value of a different shape (layer_checks
                // reports it).
                let shape_change = child.starts_with("governance")
                    && d.get(k).is_some_and(|old| {
                        (old.is_object() && !v.is_object()) || (old.is_array() && !v.is_array())
                    });
                if shape_change {
                    continue;
                }
                match d.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        merge(existing, v, layer, &child, prov);
                    }
                    // Union floors only grow: a non-list upper value never replaces the floor
                    // (layer_checks reports it as an error).
                    Some(Value::Array(existing)) if is_union_path(&child) => {
                        if let Value::Array(items) = v {
                            for item in items {
                                if !existing.contains(item) {
                                    existing.push(item.clone());
                                }
                            }
                            prov.insert(child, layer.wire());
                        }
                    }
                    None if is_union_path(&child) && !v.is_array() => {}
                    _ => {
                        let floor = match (child.as_str(), d.get(k), v) {
                            ("governance.min_autonomy", Some(old), new) => Some(json!(old
                                .as_u64()
                                .unwrap_or(0)
                                .max(new.as_u64().unwrap_or(0)))),
                            ("governance.max_autonomy", Some(old), new) => Some(json!(old
                                .as_u64()
                                .unwrap_or(100)
                                .min(new.as_u64().unwrap_or(100)))),
                            ("governance.panel.min_members", Some(old), new) => Some(json!(old
                                .as_u64()
                                .unwrap_or(2)
                                .max(new.as_u64().unwrap_or(0)))),
                            ("governance.panel.require_distinct_families", Some(old), new) => {
                                Some(json!(*old != json!(false) || *new != json!(false)))
                            }
                            _ => None,
                        };
                        prov.retain(|p, _| !p.starts_with(&format!("{child}.")));
                        record_leaves(v, layer, &child, prov);
                        d.insert(k.clone(), floor.unwrap_or_else(|| v.clone()));
                    }
                }
            }
        }
        (d, s) => {
            *d = s.clone();
            prov.insert(path.to_owned(), layer.wire());
        }
    }
}

fn record_leaves(v: &Value, layer: Layer, path: &str, prov: &mut BTreeMap<String, &'static str>) {
    match v {
        Value::Object(o) if !o.is_empty() => {
            for (k, c) in o {
                record_leaves(c, layer, &format!("{path}.{k}"), prov);
            }
        }
        _ => {
            prov.insert(path.to_owned(), layer.wire());
        }
    }
}

/// Splits a dot path (`roles.implementer.max_turns`). Asset keys may contain `/`.
pub fn split_path(path: &str) -> Vec<&str> {
    path.split('.').filter(|s| !s.is_empty()).collect()
}

pub fn get_path<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = v;
    for seg in split_path(path) {
        cur = cur.get(seg)?;
    }
    Some(cur)
}

/// Sets `path` in an object tree, creating intermediate tables.
pub fn set_path(v: &mut Value, path: &str, value: Value) -> Result<(), String> {
    let segs = split_path(path);
    let Some((last, parents)) = segs.split_last() else {
        return Err("empty config path".into());
    };
    let mut map = match std::mem::take(v) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let result = (|| {
        let mut cur = &mut map;
        for seg in parents {
            cur = cur
                .entry((*seg).to_owned())
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .ok_or_else(|| format!("`{seg}` is not a table"))?;
        }
        cur.insert((*last).to_owned(), value);
        Ok(())
    })();
    *v = Value::Object(map);
    result
}

/// Removes `path`; returns whether anything was removed. Empty parent tables are pruned.
pub fn remove_path(v: &mut Value, path: &str) -> bool {
    fn rec(v: &mut Value, segs: &[&str]) -> bool {
        let Some((first, rest)) = segs.split_first() else {
            return false;
        };
        let Some(obj) = v.as_object_mut() else {
            return false;
        };
        if rest.is_empty() {
            return obj.remove(*first).is_some();
        }
        let Some(child) = obj.get_mut(*first) else {
            return false;
        };
        let removed = rec(child, rest);
        if removed && child.as_object().is_some_and(Map::is_empty) {
            obj.remove(*first);
        }
        removed
    }
    rec(v, &split_path(path))
}

/// Resolves all four layers.
pub fn resolve(inputs: &Inputs) -> Resolved {
    let mut layers = vec![LayerDoc {
        layer: Layer::Builtin,
        doc: builtin::document(),
        sources: vec![Source {
            file: "builtin".into(),
            digest: env!("CARGO_PKG_VERSION").into(),
        }],
        diagnostics: Vec::new(),
    }];
    if let Some(g) = &inputs.global_dir {
        layers.push(load_dir(Layer::Global, g));
    }
    if let Some(repo) = &inputs.repo_root {
        let mut l = load_dir(Layer::Repo, &repo.join(".tamma"));
        repo_adapters(repo, &mut l);
        layers.push(l);
        let mut local = match &inputs.local_candidate {
            Some(doc) => LayerDoc {
                layer: Layer::Local,
                doc: doc.clone(),
                sources: vec![Source {
                    file: ".tamma/local.toml (candidate)".into(),
                    digest: file_digest(serde_json::to_string(doc).unwrap_or_default().as_bytes()),
                }],
                diagnostics: Vec::new(),
            },
            None => load_local(repo),
        };
        for (path, value) in &inputs.runtime {
            let _ = set_path(&mut local.doc, path, value.clone());
        }
        if !inputs.runtime.is_empty() {
            local.sources.push(Source {
                file: "runtime".into(),
                digest: format!("{}", inputs.runtime.len()),
            });
        }
        layers.push(local);
    } else if !inputs.runtime.is_empty() {
        let mut local = LayerDoc::empty(Layer::Local);
        for (path, value) in &inputs.runtime {
            let _ = set_path(&mut local.doc, path, value.clone());
        }
        local.sources.push(Source {
            file: "runtime".into(),
            digest: format!("{}", inputs.runtime.len()),
        });
        layers.push(local);
    }

    let mut value = json!({});
    let mut prov = BTreeMap::new();
    let mut diagnostics = Vec::new();
    for l in &layers {
        diagnostics.extend(l.diagnostics.iter().cloned());
        if l.layer != Layer::Builtin {
            diagnostics.extend(layer_checks(l));
        }
        merge(&mut value, &l.doc, l.layer, "", &mut prov);
    }
    strip_retired_decision_keys(&mut value, &mut prov);
    diagnostics.extend(validate(&value));
    let digest = tamma_workflows::canonical::content_digest(&value);
    Resolved {
        value,
        provenance: prov,
        digest,
        layers,
        diagnostics,
    }
}

/// Drops unknown `decisions.<key>` entries from the resolved config so upgraded installations
/// keep `consent` and the active points (`P1`–`P7`) valid.
fn strip_retired_decision_keys(value: &mut Value, prov: &mut BTreeMap<String, &'static str>) {
    let Some(decisions) = value.get_mut("decisions").and_then(Value::as_object_mut) else {
        return;
    };
    let retired: Vec<String> = decisions
        .keys()
        .filter(|k| {
            !tamma_decide::SETTINGS_KEYS.contains(&k.as_str())
                && !tamma_decide::POINT_IDS.contains(&k.as_str())
        })
        .cloned()
        .collect();
    for key in retired {
        decisions.remove(&key);
        let exact = format!("decisions.{key}");
        let prefix = format!("decisions.{key}.");
        prov.retain(|p, _| p != &exact && !p.starts_with(&prefix));
    }
}

// ------------------------------------------------------------------ validation

/// Key names that would carry raw credentials (only `*_ref` references are allowed).
fn is_secret_key(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    if k.ends_with("_ref") || k.ends_with("_refs") || k == "secret_requirements" {
        return false;
    }
    [
        "token",
        "secret",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "private_key",
        "client_secret",
        "refresh_token",
        "access_token",
        "credential",
        "credentials",
    ]
    .iter()
    .any(|s| k == *s || k.ends_with(&format!("_{s}")))
}

fn secret_scan(v: &Value, path: &str, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            for (k, c) in o {
                let p = format!("{path}.{k}");
                if is_secret_key(k) && !c.is_object() && !c.is_null() {
                    out.push(p);
                } else {
                    secret_scan(c, &p, out);
                }
            }
        }
        Value::Array(a) => {
            for (i, c) in a.iter().enumerate() {
                secret_scan(c, &format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
}

/// Per-layer checks: secrets, floor weakening and ADR-D7.
fn layer_checks(l: &LayerDoc) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for section in [
        "config",
        "providers",
        "chains",
        "governance",
        "connectors",
        "mcp",
        "roles",
    ] {
        if let Some(v) = l.doc.get(section) {
            let mut hits = Vec::new();
            secret_scan(v, section, &mut hits);
            for p in hits {
                out.push(
                    Diagnostic::error(
                        "CONFIG.SECRET_FORBIDDEN",
                        p,
                        "raw credentials are not allowed in config; store them in the OS vault and reference them with `*_ref`",
                    )
                    .in_layer(l.layer),
                );
            }
        }
    }
    if l.doc.get("governance").is_some_and(|g| !g.is_object())
        || l.doc["governance"]
            .get("panel")
            .is_some_and(|p| !p.is_object())
    {
        out.push(
            Diagnostic::error(
                "CONFIG.GOVERNANCE_FLOOR",
                "governance",
                "governance and governance.panel must be tables; floors cannot be replaced",
            )
            .in_layer(l.layer),
        );
    }
    let g = &l.doc["governance"];
    let mut lists: Vec<(String, &Value)> = ["always_escalate", "denied_actions"]
        .iter()
        .filter_map(|k| g.get(*k).map(|v| (format!("governance.{k}"), v)))
        .collect();
    if let Some(roles) = l.doc["roles"].as_object() {
        for (id, r) in roles {
            if let Some(v) = r.get("denied_tools") {
                lists.push((format!("roles.{id}.denied_tools"), v));
            }
        }
    }
    for (path, v) in lists {
        let ok = v.as_array().is_some_and(|a| a.iter().all(Value::is_string));
        if !ok {
            out.push(
                Diagnostic::error(
                    "CONFIG.GOVERNANCE_FLOOR",
                    path,
                    "governance floors are lists of strings; they can only be extended",
                )
                .in_layer(l.layer),
            );
        }
    }
    for (k, ok) in [
        (
            "min_members",
            g["panel"]["min_members"].is_null() || g["panel"]["min_members"].is_u64(),
        ),
        (
            "require_distinct_families",
            g["panel"]["require_distinct_families"].is_null()
                || g["panel"]["require_distinct_families"] == json!(true),
        ),
    ] {
        if !ok {
            out.push(
                Diagnostic::error(
                    "CONFIG.GOVERNANCE_FLOOR",
                    format!("governance.panel.{k}"),
                    "review-panel independence cannot be weakened",
                )
                .in_layer(l.layer),
            );
        }
    }
    if g["allow_ci_agent_dispatch"] == json!(true) {
        out.push(
            Diagnostic::error(
                "CONFIG.GOVERNANCE_FLOOR",
                "governance.allow_ci_agent_dispatch",
                "agent turns launch locally (ADR-D7); CI-runner dispatch cannot be enabled",
            )
            .in_layer(l.layer),
        );
    }
    if let Some(m) = g["min_autonomy"].as_i64() {
        if !(0..=100).contains(&m) {
            out.push(
                Diagnostic::error(
                    "CONFIG.GOVERNANCE_FLOOR",
                    "governance.min_autonomy",
                    "the autonomy floor must be an integer from 0 to 100",
                )
                .in_layer(l.layer),
            );
        }
    }
    if let Some(a) = l.doc["config"]["autonomy"].as_i64() {
        if !(0..=100).contains(&a) {
            out.push(
                Diagnostic::error(
                    "CONFIG.GOVERNANCE_FLOOR",
                    "config.autonomy",
                    "autonomy must be an integer from 0 to 100",
                )
                .in_layer(l.layer),
            );
        }
    }
    out
}

const WORKSPACE_MODES: &[&str] = &["shared", "worktree", "scratch"];

fn strs(v: &Value) -> Vec<&str> {
    v.as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// One `{{ name }}` span: its byte range in the template and its trimmed name.
fn placeholder_spans(template: &str) -> Result<Vec<(std::ops::Range<usize>, &str)>, String> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = template[from..].find("{{") {
        let start = from + rel;
        let inner = start + 2;
        let close = template[inner..]
            .find("}}")
            .ok_or_else(|| "unterminated `{{` placeholder".to_owned())?;
        let name = template[inner..inner + close].trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        {
            return Err(format!("invalid placeholder `{{{{{name}}}}}`"));
        }
        let end = inner + close + 2;
        out.push((start..end, name));
        from = end;
    }
    Ok(out)
}

/// `{{ident}}` placeholders (whitespace inside the braces is allowed); `Err` on unbalanced or
/// malformed braces.
pub fn placeholders(template: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for (_, name) in placeholder_spans(template)? {
        if !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
    }
    Ok(out)
}

/// Renders `{{ident}}` placeholders, with any whitespace inside the braces; every placeholder
/// must be supplied.
pub fn render(template: &str, vars: &Map<String, Value>) -> Result<String, String> {
    let spans = placeholder_spans(template)?;
    let mut missing: Vec<&str> = Vec::new();
    for (_, name) in &spans {
        if !vars.contains_key(*name) && !missing.contains(name) {
            missing.push(name);
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "missing template variables: {}",
            missing.join(", ")
        ));
    }
    let mut out = String::with_capacity(template.len());
    let mut last = 0;
    for (range, name) in spans {
        out.push_str(&template[last..range.start]);
        match &vars[name] {
            Value::String(s) => out.push_str(s),
            other => out.push_str(&other.to_string()),
        }
        last = range.end;
    }
    out.push_str(&template[last..]);
    Ok(out)
}

/// A name `project.setup_env` may pass through: a plain variable name outside `TAMMA_*`.
fn is_setup_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 128
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.to_ascii_uppercase().starts_with("TAMMA_")
}

/// Validates the full merged candidate.
pub fn validate(v: &Value) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if !serde_json::from_value::<tamma_decide::DecisionSettings>(v["decisions"].clone())
        .is_ok_and(|s| s.valid())
    {
        out.push(Diagnostic::error("CONFIG.INVALID_VALUE","decisions","expected consent and valid P3–P7 modes, probability thresholds, positive deadlines and retry budgets"));
    }
    for key in [
        "test_command",
        "lint_command",
        "build_command",
        "preview_command",
    ] {
        if !v["project"][key].as_array().is_some_and(|args| {
            args.len() <= 64
                && args.iter().all(|a| {
                    a.as_str()
                        .is_some_and(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
                })
        }) {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_VALUE",
                format!("project.{key}"),
                "expected a command argument array",
            ));
        }
    }
    if let Some(url) = v["project"].get("preview_url") {
        let ok = url.as_str().is_some_and(|s| {
            s.is_empty()
                || (s.len() <= 2048
                    && !s.chars().any(char::is_control)
                    && (s.starts_with("http://") || s.starts_with("https://")))
        });
        if !ok {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_VALUE",
                "project.preview_url",
                "expected empty string or http(s) URL",
            ));
        }
    }
    if !v["project"]["setup"]
        .as_str()
        .is_some_and(|s| s.len() <= 16 * 1024 && !s.contains('\0'))
    {
        out.push(Diagnostic::error(
            "CONFIG.INVALID_VALUE",
            "project.setup",
            "expected one shell command string",
        ));
    }
    if !v["project"]["setup_env"].as_array().is_some_and(|names| {
        names.len() <= 64
            && names
                .iter()
                .all(|n| n.as_str().is_some_and(is_setup_env_name))
    }) {
        out.push(Diagnostic::error(
            "CONFIG.INVALID_VALUE",
            "project.setup_env",
            "expected a list of environment variable names (not TAMMA_*)",
        ));
    }
    if !matches!(
        v["project"]["thread_mode"].as_str(),
        Some("worktree" | "local")
    ) {
        out.push(Diagnostic::error(
            "CONFIG.INVALID_VALUE",
            "project.thread_mode",
            "expected worktree or local",
        ));
    }
    if v["project"]
        .get("test_command_declined")
        .is_some_and(|on| !on.is_boolean())
    {
        out.push(Diagnostic::error(
            "CONFIG.INVALID_VALUE",
            "project.test_command_declined",
            "expected a boolean",
        ));
    }
    for key in ["test_command_fingerprint", "lint_command_fingerprint"] {
        if v["project"].get(key).is_some_and(|f| {
            !f.as_str().is_some_and(|f| {
                f.is_empty() || (f.len() == 64 && f.bytes().all(|b| b.is_ascii_hexdigit()))
            })
        }) {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_VALUE",
                format!("project.{key}"),
                "expected a SHA-256 hex digest",
            ));
        }
    }
    if v["project"]
        .get("lint_command_declined")
        .is_some_and(|offer| {
            !offer.as_array().is_some_and(|commands| {
                commands.len() <= 64
                    && commands.iter().all(|c| {
                        c.as_array().is_some_and(|args| {
                            !args.is_empty()
                                && args.len() <= 64
                                && args
                                    .iter()
                                    .all(|a| a.as_str().is_some_and(|s| s.len() <= 4096))
                        })
                    })
            })
        })
    {
        out.push(Diagnostic::error(
            "CONFIG.INVALID_VALUE",
            "project.lint_command_declined",
            "expected a list of command argument arrays",
        ));
    }
    if v["project"]
        .get("jev_reasoning")
        .is_some_and(|on| !on.is_boolean())
    {
        out.push(Diagnostic::error(
            "CONFIG.INVALID_VALUE",
            "project.jev_reasoning",
            "expected a boolean",
        ));
    }
    if let Some(mode) = v["project"].get("visual_verify") {
        let ok =
            mode.is_boolean() || matches!(mode.as_str(), Some("auto" | "enabled" | "disabled"));
        if !ok {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_VALUE",
                "project.visual_verify",
                "expected \"auto\", \"enabled\", \"disabled\", or a boolean",
            ));
        }
    }
    for key in ["enabled", "cross_project"] {
        if !v["agents"]["messaging"][key].is_boolean() {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_VALUE",
                format!("agents.messaging.{key}"),
                "messaging settings must be booleans",
            ));
        }
    }
    let min = v["governance"]["min_autonomy"].as_u64().unwrap_or(0);
    let max = v["governance"]["max_autonomy"].as_u64().unwrap_or(100);
    match v["config"]["autonomy"].as_u64() {
        Some(a) if (min..=max).contains(&a) => {}
        _ => out.push(Diagnostic::error(
            "CONFIG.GOVERNANCE_FLOOR",
            "config.autonomy",
            format!("autonomy must be an integer from {min} to {max}"),
        )),
    }
    match v["config"]["max_depth"].as_u64() {
        Some(1..=8) => {}
        _ => out.push(Diagnostic::error(
            "CONFIG.INVALID_VALUE",
            "config.max_depth",
            "max_depth must be an integer from 1 to 8",
        )),
    }

    let prompts = v["prompts"].as_object();
    let roles = v["roles"].as_object().cloned().unwrap_or_default();
    for (id, r) in &roles {
        let p = format!("roles.{id}");
        if !r.is_object() {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_ROLE",
                p,
                "a role must be a table",
            ));
            continue;
        }
        for field in ["display_name", "description", "prompt_template"] {
            if !r[field].as_str().is_some_and(|s| !s.is_empty()) {
                out.push(Diagnostic::error(
                    "CONFIG.INVALID_ROLE",
                    format!("{p}.{field}"),
                    format!("`{field}` is required"),
                ));
            }
        }
        if let Some(t) = r["prompt_template"].as_str() {
            if prompts.is_none_or(|m| !m.contains_key(t)) {
                out.push(Diagnostic::error(
                    "CONFIG.UNRESOLVED_REFERENCE",
                    format!("{p}.prompt_template"),
                    format!("prompt template `{t}` does not exist in any layer"),
                ));
            }
        }
        match r["default_workspace_mode"].as_str() {
            Some(m) if WORKSPACE_MODES.contains(&m) => {}
            _ => out.push(Diagnostic::error(
                "CONFIG.INVALID_ROLE",
                format!("{p}.default_workspace_mode"),
                "default_workspace_mode must be shared, worktree or scratch",
            )),
        }
        let allowed = strs(&r["allowed_tools"]);
        let denied = strs(&r["denied_tools"]);
        if let Some(both) = allowed.iter().find(|t| denied.contains(t)) {
            // Denials compose as a floor across layers, so an upper layer may deny a tool a
            // lower layer allows: deny wins, and this is only worth a warning.
            out.push(Diagnostic::warning(
                "CONFIG.TOOL_DENIED_OVERRIDES_ALLOW",
                format!("{p}.allowed_tools"),
                format!("`{both}` is both allowed and denied (deny wins)"),
            ));
        }
        for d in strs(&r["produces_documents"]) {
            if DocumentTypeKey::parse(d).is_err() {
                out.push(Diagnostic::error(
                    "CONFIG.UNKNOWN_DOCUMENT_TYPE",
                    format!("{p}.produces_documents"),
                    format!("`{d}` is not one of the 18 canonical document types"),
                ));
            }
        }
        match r["max_turns"].as_u64() {
            Some(1..=1000) => {}
            _ => out.push(Diagnostic::error(
                "CONFIG.INVALID_ROLE",
                format!("{p}.max_turns"),
                "max_turns must be 1-1000",
            )),
        }
        match r["max_concurrent_instances"].as_u64() {
            Some(1..=32) => {}
            _ => out.push(Diagnostic::error(
                "CONFIG.INVALID_ROLE",
                format!("{p}.max_concurrent_instances"),
                "max_concurrent_instances must be 1-32",
            )),
        }
    }
    if let Some(aliases) = v["config"]["aliases"].as_object() {
        for (from, to) in aliases {
            if !to.as_str().is_some_and(|t| roles.contains_key(t)) {
                out.push(Diagnostic::error(
                    "CONFIG.UNRESOLVED_REFERENCE",
                    format!("config.aliases.{from}"),
                    "alias target is not a defined role",
                ));
            }
        }
    }
    for key in DocumentTypeKey::ALL {
        if v["documents"].get(key.wire()).is_none() {
            out.push(Diagnostic::error(
                "CONFIG.MISSING_TEMPLATE",
                format!("documents.{}", key.wire()),
                "every canonical document type needs a template",
            ));
        }
    }
    for section in ["prompts", "documents", "forge"] {
        if let Some(m) = v[section].as_object() {
            for (k, a) in m {
                if let Some(body) = a["body"].as_str() {
                    if let Err(e) = placeholders(body) {
                        out.push(Diagnostic::error(
                            "CONFIG.TEMPLATE_SYNTAX",
                            format!("{section}.{k}"),
                            e,
                        ));
                    }
                }
            }
        }
    }
    out.extend(validate_studio(&v["config"]["studio"]));
    out
}

/// The desktop Config Studio rules (apps/desktop `validateConfig`).
fn validate_studio(s: &Value) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if s.is_null() {
        return out;
    }
    let p = "config.studio";
    if let Some(v) = s["switching"].get("failoverAtPct") {
        if !v.as_i64().is_some_and(|f| (50..=100).contains(&f)) {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_VALUE",
                format!("{p}.switching.failoverAtPct"),
                "failover threshold must be an integer from 50 to 100",
            ));
        }
    }
    if let Some(v) = s["review"].get("minApprovals") {
        if !v.as_i64().is_some_and(|a| (0..=3).contains(&a)) {
            out.push(Diagnostic::error(
                "CONFIG.INVALID_VALUE",
                format!("{p}.review.minApprovals"),
                "min approvals must be an integer from 0 to 3",
            ));
        }
    }
    if let Some(tasks) = s["tasks"].as_object() {
        for (kind, list) in tasks {
            let items = strs(list);
            if items.is_empty() {
                out.push(Diagnostic::error(
                    "CONFIG.INVALID_VALUE",
                    format!("{p}.tasks.{kind}"),
                    format!("{kind} needs at least one model"),
                ));
            }
            let mut seen = BTreeSet::new();
            let mut has_duplicate = false;
            for m in &items {
                if !is_model_ref(m) {
                    out.push(Diagnostic::error(
                        "CONFIG.INVALID_VALUE",
                        format!("{p}.tasks.{kind}"),
                        format!("`{m}` is not a provider/model id"),
                    ));
                }
                if !seen.insert(*m) {
                    has_duplicate = true;
                }
            }
            if has_duplicate {
                out.push(Diagnostic::error(
                    "CONFIG.INVALID_VALUE",
                    format!("{p}.tasks.{kind}"),
                    format!("{kind} lists a model twice"),
                ));
            }
        }
    }
    out
}

fn is_model_ref(m: &str) -> bool {
    let Some((p, model)) = m.split_once('/') else {
        return false;
    };
    let ok = |s: &str, extra: &[u8]| {
        !s.is_empty()
            && s.bytes()
                .next()
                .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && s.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || b == b'-'
                    || b == b'_'
                    || extra.contains(&b)
            })
    };
    let (model, account) = model
        .split_once('#')
        .map_or((model, None), |(m, id)| (m, Some(id)));
    let valid_account =
        account.is_none_or(|id| ok(&id.trim_end_matches("#default").to_ascii_lowercase(), &[]));
    valid_account && ok(&p.to_ascii_lowercase(), &[]) && ok(&model.to_ascii_lowercase(), b".:/@")
}

/// Lightweight conventions / skills / MCP discovery view (AC4). Repository-defined MCP server
/// commands require an explicitly trusted repository before they may run.
pub fn context_mounts(r: &Resolved, repo_trusted: bool, role: Option<&str>) -> Value {
    let role_id = role.and_then(|x| r.role_id(x));
    let mounts: Vec<String> = role_id
        .as_deref()
        .and_then(|id| r.value["roles"][id]["mcp_mounts"].as_array())
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let mut servers = Vec::new();
    let mut blocked = Vec::new();
    if let Some(m) = r.value["mcp"]["servers"].as_object() {
        for (name, s) in m {
            // Repo-controlled if the repository (or local layer) set *any* field of the server:
            // changing args / env of a trusted command is as dangerous as the command itself.
            let prefix = format!("mcp.servers.{name}");
            let layers: Vec<&str> = r
                .provenance
                .iter()
                .filter(|(p, _)| *p == &prefix || p.starts_with(&format!("{prefix}.")))
                .map(|(_, l)| *l)
                .collect();
            let repo_touched = layers.iter().any(|l| matches!(*l, "repo" | "local"));
            let layer = if repo_touched {
                "repo"
            } else {
                layers.first().copied().unwrap_or("builtin")
            };
            let from_repo = repo_touched && s.get("command").is_some();
            let roles = strs(&s["roles"]);
            let applies = role_id
                .as_deref()
                .is_none_or(|id| roles.is_empty() || roles.contains(&"*") || roles.contains(&id));
            let status = if from_repo && !repo_trusted {
                "blocked_untrusted_repo"
            } else {
                "available"
            };
            if !applies {
                continue;
            }
            let required = s["required"] == json!(true) || mounts.iter().any(|m| m == name);
            if required && status != "available" {
                blocked.push(name.clone());
            }
            servers.push(
                json!({"name": name, "layer": layer, "status": status, "required": required}),
            );
        }
    }
    for m in &mounts {
        if r.value["mcp"]["servers"].get(m).is_none() {
            blocked.push(m.clone());
        }
    }
    let conventions: Vec<Value> = r.value["conventions"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, a)| json!({"id": k, "digest": a["digest"], "layer": r.provenance.get(&format!("conventions.{k}")).copied().unwrap_or("builtin")}))
                .collect()
        })
        .unwrap_or_default();
    let skills: Vec<Value> = r.value["skills"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, s)| json!({"id": k, "name": s["name"], "description": s["description"], "digest": s["digest"]}))
                .collect()
        })
        .unwrap_or_default();
    json!({
        "role": role_id,
        "mcp_servers": servers,
        "blocked_required_mounts": blocked,
        "runnable": blocked.is_empty(),
        "conventions": conventions,
        "skills": skills,
    })
}
