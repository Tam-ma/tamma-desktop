//! Tooling for flow definitions that live outside the app (#962 W0): the engine's catalog as
//! data, the code floors a flow may not loosen, and the check `tamma flow check` runs on a
//! folder of definitions before they are deployed to a store.
//!
//! Output names ids, versions, hashes, finding codes and JSON pointers (keys only), never a
//! value from a definition: a check's report can go to a public log.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::shared_flows::{
    self, EngineAtLeast, FlowVersion, SharedFlow, ENGINE_API_VERSION, PRIMITIVES,
};

/// The definition format the schema below describes.
pub const DEFINITION_FORMAT: u32 = 1;
/// The format schema's file name, next to the catalog in `crates/tamma-workflows/flows/`.
pub const SCHEMA_FILE: &str = "shared-flow.schema.json";
/// The catalog's file name, generated from code and checked in.
pub const CATALOG_FILE: &str = "flow-catalog.v1.json";
/// The catalog format.
pub const CATALOG_FORMAT: u32 = 1;
/// The largest version file a store holds (docs/STORE.md in Tam-ma/flows).
pub const MAX_VERSION_BYTES: usize = 4 << 20;
/// The largest index a store holds.
pub const MAX_INDEX_BYTES: usize = 1 << 20;

const SCHEMA_TEXT: &str = include_str!("../flows/shared-flow.schema.json");

/// The engine version that introduced each feature a definition can use: `kind:<stage kind>`
/// and `action:<primitive>`. A definition must declare at least the highest one it uses.
const FEATURES: &[(&str, u32)] = &[
    ("kind:action", 1),
    ("action:repos.find", 1),
    ("action:repos.record", 1),
    ("action:repos.report", 1),
];

/// A code floor on one parameter: a flow may ask for at most `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Floor {
    pub param: &'static str,
    pub max: u64,
}

const FIND_FLOORS: &[Floor] = &[
    Floor {
        param: "max_depth",
        max: tamma_git::repos::FLOORS.depth as u64,
    },
    Floor {
        param: "max_entries",
        max: tamma_git::repos::FLOORS.entries as u64,
    },
    Floor {
        param: "deadline_ms",
        max: tamma_git::repos::FLOORS.deadline_ms,
    },
];

/// The floors of the primitive `action`.
pub fn floors(action: &str) -> &'static [Floor] {
    match action {
        "repos.find" => FIND_FLOORS,
        _ => &[],
    }
}

/// The first parameter of `params` above a floor of `action`, with that floor.
pub fn loosened_floor(action: &str, params: &Value) -> Option<(&'static str, u64)> {
    floors(action).iter().find_map(|f| {
        let asked = params.get(f.param)?.as_u64()?;
        (asked > f.max).then_some((f.param, f.max))
    })
}

/// The parameters each primitive takes, as a JSON Schema. A floor is its parameter's maximum.
fn inputs(action: &str) -> Option<Value> {
    let max = |param: &str| {
        floors(action)
            .iter()
            .find(|f| f.param == param)
            .map(|f| f.max)
    };
    let strings = json!({"type": "array", "items": {"type": "string", "minLength": 1}});
    let schema = match action {
        "repos.find" => json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["roots", "max_depth", "skip", "skip_case", "descend_into_repos",
                         "max_entries", "deadline_ms"],
            "properties": {
                "roots": strings,
                "max_depth": {"type": "integer", "minimum": 0, "maximum": max("max_depth")},
                "skip": strings,
                "skip_case": {"enum": ["platform", "sensitive", "insensitive"]},
                "descend_into_repos": {"type": "boolean"},
                "max_entries": {"type": "integer", "minimum": 0, "maximum": max("max_entries")},
                "deadline_ms": {"type": "integer", "minimum": 0, "maximum": max("deadline_ms")},
            },
        }),
        "repos.record" => json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["on_gone"],
            "properties": {"on_gone": {"enum": ["mark_missing", "forget"]}},
        }),
        "repos.report" => json!({"type": "object", "additionalProperties": false}),
        _ => return None,
    };
    Some(schema)
}

/// The definition format's JSON Schema.
pub fn definition_schema() -> Value {
    serde_json::from_str(SCHEMA_TEXT).expect("the built-in format schema is JSON")
}

/// Every feature and the engine version that introduced it.
pub fn features() -> BTreeMap<String, u32> {
    FEATURES
        .iter()
        .map(|(k, v)| ((*k).to_owned(), *v))
        .collect()
}

/// The lowest engine that has every feature `doc` uses, by the table `features`.
pub fn min_engine_with(features: &BTreeMap<String, u32>, doc: &Value) -> u32 {
    let stages = doc["stages"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    stages
        .iter()
        .flat_map(|s| {
            [
                s["kind"].as_str().map(|k| format!("kind:{k}")),
                s["action"].as_str().map(|a| format!("action:{a}")),
            ]
        })
        .flatten()
        .filter_map(|f| features.get(&f).copied())
        .fold(1, u32::max)
}

/// The engine's catalog, `flow-catalog.v1.json`: what a definition can name, and the limits
/// code keeps. Readers ignore fields they do not know.
pub fn catalog() -> Value {
    let matrix = tamma_decide::matrix::shipped_matrix();
    let actions: Vec<Value> = PRIMITIVES
        .iter()
        .map(|p| {
            let level = matrix
                .canonical_action_id(p.action_key)
                .and_then(|id| matrix.action_by_id(id))
                .map(|a| a.level);
            json!({
                "id": p.id,
                "title": p.title,
                "level": level,
                "mutating": p.mutating,
                "inputs": inputs(p.id),
                // Primitives run under the engine, not an AI role.
                "roles": [],
                "outcomes": p.outcomes,
                "floors": floors(p.id).iter()
                    .map(|f| json!({"param": f.param, "max": f.max}))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "source": "tamma-desktop",
        "version": CATALOG_FORMAT,
        "definitionFormat": DEFINITION_FORMAT,
        "actions": actions,
        // Shared flows have no flow-level limits yet.
        "flowFloors": [],
        "engine": {
            "baseline": 1,
            "current": ENGINE_API_VERSION,
            "features": features(),
        },
    })
}

/// The catalog as it is checked in.
pub fn catalog_text() -> String {
    let mut text = serde_json::to_string_pretty(&catalog()).expect("a JSON value serializes");
    text.push('\n');
    text
}

// --- check ------------------------------------------------------------------------------

/// What `--against` names: a folder of published definitions, or a store index (signed or its
/// bare payload). Only their hashes are compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Against {
    Folder(PathBuf),
    Index(PathBuf),
}

/// A version that was read and went through every check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Checked {
    pub id: String,
    pub version: String,
    pub sha256: String,
}

/// One thing wrong. `at` is a JSON pointer into the definition (keys only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// A file that is not where a definition belongs, relative to its folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// What would satisfy the check: `major`, `>=2`, `<=6`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub checked: Vec<Checked>,
    pub findings: Vec<Finding>,
}

/// A folder or index that cannot be read: a usage or I/O error, not a finding. The message
/// names paths, ids and versions only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckError(pub String);

impl std::fmt::Display for CheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CheckError {}

/// The change from one version to the next, by what it does to the flow's contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bump {
    Patch,
    Minor,
    Major,
}

impl Bump {
    fn name(self) -> &'static str {
        match self {
            Bump::Patch => "patch",
            Bump::Minor => "minor",
            Bump::Major => "major",
        }
    }

    /// Whether going from `from` to `to` is at least this bump.
    fn met_by(self, from: FlowVersion, to: FlowVersion) -> bool {
        match self {
            Bump::Major => to.major > from.major,
            Bump::Minor => {
                to.major > from.major || (to.major == from.major && to.minor > from.minor)
            }
            Bump::Patch => to > from,
        }
    }
}

/// The bump going from `old` to `new` needs. Major: a step id gone, a kept step's action
/// changed, kept steps reordered, or a trigger gone. Minor: a step or trigger added, a higher
/// engine, or a change to the flows it starts. Anything else: patch.
pub fn needed_bump(old: &SharedFlow, new: &SharedFlow) -> Bump {
    let steps = |f: &SharedFlow| -> Vec<(String, String)> {
        f.stages
            .iter()
            .filter_map(|s| match s {
                crate::engine::StageDef::Action {
                    stage_id, action, ..
                } => Some((stage_id.clone(), action.clone())),
                _ => None,
            })
            .collect()
    };
    let (was, now) = (steps(old), steps(new));
    let now_ids: BTreeSet<&str> = now.iter().map(|(id, _)| id.as_str()).collect();
    let was_ids: BTreeSet<&str> = was.iter().map(|(id, _)| id.as_str()).collect();
    let kept_was: Vec<&(String, String)> = was
        .iter()
        .filter(|(id, _)| now_ids.contains(id.as_str()))
        .collect();
    let kept_now: Vec<&(String, String)> = now
        .iter()
        .filter(|(id, _)| was_ids.contains(id.as_str()))
        .collect();
    let trigger_gone = old.triggers.keys().any(|t| !new.triggers.contains_key(t));
    if kept_was.len() < was.len() || kept_was != kept_now || trigger_gone {
        return Bump::Major;
    }
    let added = now.len() > was.len() || new.triggers.len() > old.triggers.len();
    if added
        || new.requires.engine.0 > old.requires.engine.0
        || new.requires.flows != old.requires.flows
    {
        return Bump::Minor;
    }
    Bump::Patch
}

fn hex_sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn pointer_key(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// Every property name a JSON Schema declares, at any depth.
fn declared_names(schema: &Value, out: &mut BTreeSet<String>) {
    match schema {
        Value::Object(map) => {
            if let Some(props) = map.get("properties").and_then(Value::as_object) {
                out.extend(props.keys().cloned());
            }
            map.values().for_each(|v| declared_names(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| declared_names(v, out)),
        _ => {}
    }
}

/// `pointer` up to its first segment that is neither a name `schema` declares nor an index: a
/// key the author made up can hold anything, so it is not repeated.
fn declared_pointer(schema: &Value, pointer: &str) -> String {
    let mut names = BTreeSet::new();
    declared_names(schema, &mut names);
    pointer
        .split('/')
        .skip(1)
        .take_while(|s| names.contains(*s) || s.parse::<usize>().is_ok_and(|i| i < 10_000))
        .map(|s| format!("/{s}"))
        .collect()
}

fn schema_validator() -> &'static jsonschema::Validator {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        jsonschema::validator_for(&definition_schema())
            .expect("the built-in format schema is valid")
    })
}

/// The inputs schema of the primitive `action`, with its validator.
fn inputs_validator(action: &str) -> Option<&'static (Value, jsonschema::Validator)> {
    static V: OnceLock<BTreeMap<&'static str, (Value, jsonschema::Validator)>> = OnceLock::new();
    V.get_or_init(|| {
        PRIMITIVES
            .iter()
            .filter_map(|p| {
                let schema = inputs(p.id)?;
                let v =
                    jsonschema::validator_for(&schema).expect("a built-in inputs schema is valid");
                Some((p.id, (schema, v)))
            })
            .collect()
    })
    .get(action)
}

/// One definition file as found in a folder.
struct File {
    id: String,
    version: FlowVersion,
    folder: usize,
    sha256: String,
    /// The parsed definition, when every check ran on it.
    doc: Option<Value>,
}

fn read_dir_sorted(dir: &Path) -> Result<Vec<std::fs::DirEntry>, CheckError> {
    let mut entries = std::fs::read_dir(dir)
        .map_err(|e| CheckError(format!("cannot read {}: {e}", dir.display())))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| CheckError(format!("cannot read {}: {e}", dir.display())))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    Ok(entries)
}

fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// Every `<id>/<version>.json` in `dir`, as `(id, version, path)`; anything else is reported
/// through `stray` with its path relative to `dir`.
fn walk(
    dir: &Path,
    stray: &mut dyn FnMut(String),
) -> Result<Vec<(String, FlowVersion, PathBuf)>, CheckError> {
    if !dir.is_dir() {
        return Err(CheckError(format!("{} is not a folder", dir.display())));
    }
    let mut found = Vec::new();
    for entry in read_dir_sorted(dir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_hidden(&name) {
            continue;
        }
        if !entry.path().is_dir() {
            stray(name);
            continue;
        }
        for file in read_dir_sorted(&entry.path())? {
            let file_name = file.file_name().to_string_lossy().into_owned();
            if is_hidden(&file_name) {
                continue;
            }
            let version = file_name
                .strip_suffix(".json")
                .and_then(|v| FlowVersion::try_from(v.to_owned()).ok());
            match version {
                Some(v) if file.path().is_file() => found.push((name.clone(), v, file.path())),
                _ => stray(format!("{name}/{file_name}")),
            }
        }
    }
    Ok(found)
}

fn read_capped(path: &Path, cap: usize) -> Result<Option<Vec<u8>>, CheckError> {
    let err = |e: std::io::Error| CheckError(format!("cannot read {}: {e}", path.display()));
    let len = std::fs::metadata(path).map_err(err)?.len();
    if len > cap as u64 {
        return Ok(None);
    }
    std::fs::read(path).map(Some).map_err(err)
}

/// Checks the definitions in `folders` (merged) against what `against` says was published.
pub fn check(folders: &[&Path], against: &[Against]) -> Result<Report, CheckError> {
    check_with_features(folders, against, &features())
}

/// [`check`] with the engine version that introduced each feature (see [`features`]).
pub fn check_with_features(
    folders: &[&Path],
    against: &[Against],
    features: &BTreeMap<String, u32>,
) -> Result<Report, CheckError> {
    let mut report = Report::default();
    let mut files: Vec<File> = Vec::new();
    for (index, dir) in folders.iter().enumerate() {
        let mut strays = Vec::new();
        let found = walk(dir, &mut |file| strays.push(file))?;
        for file in strays {
            report.findings.push(Finding {
                code: "path",
                file: Some(file),
                ..Finding::default()
            });
        }
        for (id, version, path) in found {
            let Some(bytes) = read_capped(&path, MAX_VERSION_BYTES)? else {
                report.findings.push(Finding {
                    code: "size",
                    flow: Some(id),
                    version: Some(version.to_string()),
                    needs: Some(format!("<={MAX_VERSION_BYTES}")),
                    ..Finding::default()
                });
                continue;
            };
            let mut file = File {
                id,
                version,
                folder: index,
                sha256: hex_sha256(&bytes),
                doc: None,
            };
            let (doc, findings) = check_file(&file, &bytes, features);
            file.doc = doc;
            report.findings.extend(findings);
            files.push(file);
        }
    }
    files.sort_by(|a, b| (&a.id, a.version).cmp(&(&b.id, b.version)));
    report
        .findings
        .sort_by(|a, b| (&a.flow, &a.version, &a.file).cmp(&(&b.flow, &b.version, &b.file)));
    for f in &files {
        if f.doc.is_some() {
            report.checked.push(Checked {
                id: f.id.clone(),
                version: f.version.to_string(),
                sha256: f.sha256.clone(),
            });
        }
    }
    let published = published(against)?;
    report.findings.extend(across(&files, &published));
    Ok(report)
}

/// The checks on one file. Returns the definition when every check ran.
fn check_file(
    file: &File,
    bytes: &[u8],
    features: &BTreeMap<String, u32>,
) -> (Option<Value>, Vec<Finding>) {
    let finding = |code: &'static str, at: Option<String>, needs: Option<String>| Finding {
        code,
        flow: Some(file.id.clone()),
        version: Some(file.version.to_string()),
        sha256: Some(file.sha256.clone()),
        file: None,
        at,
        needs,
    };
    let mut out = Vec::new();
    let Ok(doc) = serde_json::from_slice::<Value>(bytes) else {
        return (None, vec![finding("json", None, None)]);
    };
    if doc["id"].as_str() != Some(file.id.as_str())
        || doc["version"].as_str() != Some(file.version.to_string().as_str())
    {
        return (None, vec![finding("path", None, None)]);
    }
    // The engine first: a definition for a newer engine may use what this one cannot read.
    let declared = doc["requires"]["engine"]
        .as_str()
        .and_then(|e| EngineAtLeast::try_from(e.to_owned()).ok());
    if let Some(engine) = declared.filter(|e| e.0 > ENGINE_API_VERSION) {
        let needs = Some(String::from(engine));
        return (None, vec![finding("engine_too_new", None, needs)]);
    }
    let schema = schema_validator();
    let pointers: BTreeSet<String> = schema
        .iter_errors(&doc)
        .map(|e| declared_pointer(&definition_schema(), e.instance_path.as_str()))
        .collect();
    if !pointers.is_empty() {
        let found = pointers
            .into_iter()
            .map(|at| finding("schema", Some(at), None));
        return (None, found.collect());
    }
    let stages = doc["stages"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut started: Vec<(String, String)> = Vec::new();
    for (i, stage) in stages.iter().enumerate() {
        let action = stage["action"].as_str().unwrap_or_default();
        let params = &stage["params"];
        let base = format!("/stages/{i}/params");
        if let Some(flow) = params["flow"].as_str() {
            started.push((flow.to_owned(), format!("{base}/flow")));
        }
        let Some((schema, validator)) = inputs_validator(action) else {
            out.push(finding("action", Some(format!("/stages/{i}/action")), None));
            continue;
        };
        let mut floored = BTreeSet::new();
        for f in floors(action) {
            if params[f.param].as_u64().is_some_and(|asked| asked > f.max) {
                let at = format!("{base}/{}", pointer_key(f.param));
                floored.insert(at.clone());
                out.push(finding("floor", Some(at), Some(format!("<={}", f.max))));
            }
        }
        let inputs: BTreeSet<String> = validator
            .iter_errors(params)
            .map(|e| {
                let at = declared_pointer(schema, e.instance_path.as_str());
                format!("{base}{at}")
            })
            .filter(|at| !floored.contains(at))
            .collect();
        out.extend(
            inputs
                .into_iter()
                .map(|at| finding("inputs", Some(at), None)),
        );
    }
    let need = min_engine_with(features, &doc);
    if declared.is_some_and(|d| d.0 < need) {
        out.push(finding("engine_too_low", None, Some(format!(">={need}"))));
    }
    // The outcomes a trigger counts are ones its last step's primitive gives.
    let last = stages
        .last()
        .and_then(|s| s["action"].as_str())
        .and_then(shared_flows::primitive);
    if let (Some(last), Some(triggers)) = (last, doc["triggers"].as_object()) {
        for (name, rule) in triggers {
            for (j, o) in rule["outcomes"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                if !o.as_str().is_some_and(|o| last.outcomes.contains(&o)) {
                    let at = format!("/triggers/{}/outcomes/{j}", pointer_key(name));
                    out.push(finding("outcome", Some(at), None));
                }
            }
        }
    }
    let declared_flows = doc["requires"]["flows"].as_object();
    for (flow, at) in &started {
        if !declared_flows.is_some_and(|d| d.contains_key(flow)) {
            out.push(finding("flow_undeclared", Some(at.clone()), None));
        }
    }
    for flow in declared_flows.into_iter().flat_map(|d| d.keys()) {
        if !started.iter().any(|(s, _)| s == flow) {
            let at = format!("/requires/flows/{}", pointer_key(flow));
            out.push(finding("flow_unused", Some(at), None));
        }
    }
    // Last, the app's own loader: anything it refuses that the checks above did not name.
    if out.is_empty() {
        let text = String::from_utf8_lossy(bytes);
        let loaded = shared_flows::load(&[(file.id.as_str(), &text)]);
        if loaded.broken(&file.id).is_some() {
            out.push(finding("loader", None, None));
        }
    }
    (Some(doc), out)
}

/// What `against` says was published: `(id, version) → sha256`, merged.
fn published(against: &[Against]) -> Result<BTreeMap<(String, FlowVersion), String>, CheckError> {
    let mut all = BTreeMap::new();
    for source in against {
        let found = match source {
            Against::Folder(dir) => {
                let mut map = BTreeMap::new();
                for (id, version, path) in walk(dir, &mut |_| {})? {
                    let bytes = std::fs::read(&path)
                        .map_err(|e| CheckError(format!("cannot read {}: {e}", path.display())))?;
                    map.insert((id, version), hex_sha256(&bytes));
                }
                map
            }
            Against::Index(path) => index_hashes(path)?,
        };
        for (key, sha) in found {
            if let Some(was) = all.insert(key.clone(), sha.clone()) {
                if was != sha {
                    return Err(CheckError(format!(
                        "two --against sources disagree on {}@{}",
                        key.0, key.1
                    )));
                }
            }
        }
    }
    Ok(all)
}

/// The hashes a store index lists. A signed index is decoded, not verified: the deploy and
/// the app verify it; here it only says what was published.
fn index_hashes(path: &Path) -> Result<BTreeMap<(String, FlowVersion), String>, CheckError> {
    let bad = |why: &str| CheckError(format!("{} is not a flow index: {why}", path.display()));
    let bytes = read_capped(path, MAX_INDEX_BYTES)?.ok_or_else(|| bad("too large"))?;
    let mut doc: Value = serde_json::from_slice(&bytes).map_err(|_| bad("not JSON"))?;
    if let Some(payload) = doc["payload"].as_str() {
        use base64::Engine as _;
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload.trim_end_matches('='))
            .map_err(|_| bad("the payload is not base64url"))?;
        doc = serde_json::from_slice(&raw).map_err(|_| bad("the payload is not JSON"))?;
    }
    let flows = doc["flows"].as_object().ok_or_else(|| bad("no flows"))?;
    let mut map = BTreeMap::new();
    for (id, entry) in flows {
        let versions = entry["versions"]
            .as_object()
            .ok_or_else(|| bad("a flow has no versions"))?;
        for (version, v) in versions {
            let parsed = FlowVersion::try_from(version.clone())
                .map_err(|_| bad("a version is not major.minor.patch"))?;
            let sha = v["sha256"]
                .as_str()
                .ok_or_else(|| bad("a version has no sha256"))?;
            map.insert((id.clone(), parsed), sha.to_owned());
        }
    }
    Ok(map)
}

/// The checks across files: duplicates, published versions, bumps and required flows.
fn across(files: &[File], published: &BTreeMap<(String, FlowVersion), String>) -> Vec<Finding> {
    let mut out = Vec::new();
    let of = |id: &str, version: FlowVersion| Finding {
        flow: Some(id.to_owned()),
        version: Some(version.to_string()),
        ..Finding::default()
    };
    let mut by_id: BTreeMap<&str, Vec<&File>> = BTreeMap::new();
    for f in files {
        by_id.entry(f.id.as_str()).or_default().push(f);
    }
    for (id, versions) in &by_id {
        let folders: BTreeSet<usize> = versions.iter().map(|f| f.folder).collect();
        if folders.len() > 1 {
            out.push(Finding {
                code: "duplicate",
                flow: Some((*id).to_owned()),
                ..Finding::default()
            });
        }
        let newest_published = published
            .keys()
            .filter(|(p, _)| p == id)
            .map(|(_, v)| *v)
            .max();
        for (i, new) in versions.iter().enumerate() {
            if published.contains_key(&(new.id.clone(), new.version)) {
                continue;
            }
            if newest_published.is_some_and(|n| n > new.version) {
                out.push(Finding {
                    code: "below_newest",
                    sha256: Some(new.sha256.clone()),
                    ..of(id, new.version)
                });
                continue;
            }
            // The same version twice is already a `duplicate`.
            let old = i.checked_sub(1).map(|p| versions[p]);
            let Some(old) = old.filter(|o| o.version != new.version) else {
                continue;
            };
            let parse = |f: &File| {
                f.doc
                    .clone()
                    .and_then(|d| serde_json::from_value::<SharedFlow>(d).ok())
            };
            if let (Some(o), Some(n)) = (parse(old), parse(new)) {
                let needs = needed_bump(&o, &n);
                if !needs.met_by(old.version, new.version) {
                    out.push(Finding {
                        code: "bump",
                        sha256: Some(new.sha256.clone()),
                        needs: Some(needs.name().to_owned()),
                        ..of(id, new.version)
                    });
                }
            }
        }
    }
    // Every range a flow requires matches a version here or published.
    let known: BTreeSet<(&str, FlowVersion)> = files
        .iter()
        .map(|f| (f.id.as_str(), f.version))
        .chain(published.keys().map(|(id, v)| (id.as_str(), *v)))
        .collect();
    for f in files {
        let Some(flows) = f
            .doc
            .as_ref()
            .and_then(|d| d["requires"]["flows"].as_object())
        else {
            continue;
        };
        for (flow, range) in flows {
            let range = range
                .as_str()
                .and_then(|r| shared_flows::FlowRange::try_from(r.to_owned()).ok());
            let met = range.is_some_and(|r| {
                known
                    .iter()
                    .any(|(id, v)| *id == flow.as_str() && r.matches(*v))
            });
            if !met {
                out.push(Finding {
                    code: "flow_range",
                    sha256: Some(f.sha256.clone()),
                    at: Some(format!("/requires/flows/{}", pointer_key(flow))),
                    ..of(&f.id, f.version)
                });
            }
        }
    }
    for ((id, version), sha) in published {
        match files.iter().find(|f| &f.id == id && f.version == *version) {
            Some(f) if &f.sha256 != sha => out.push(Finding {
                code: "changed",
                sha256: Some(f.sha256.clone()),
                ..of(id, *version)
            }),
            Some(_) => {}
            None => out.push(Finding {
                code: "removed",
                sha256: Some(sha.clone()),
                ..of(id, *version)
            }),
        }
    }
    out
}
