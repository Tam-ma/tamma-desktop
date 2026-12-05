//! In-memory staging and verification of a `tamma-local-export-v1.tar.gz` archive.
//!
//! Nothing touches the database or the filesystem until every check passes:
//! bounded decompression, safe entry paths (no absolute paths, `..`, links, devices or
//! duplicates), an allowlisted layout, the Ed25519 manifest signature from a trusted
//! exporter key, per-component SHA-256 / byte-count checks, schema validation, a secret
//! scan (paths and categories only — never the value) and document lineage.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Component, Path};

use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::TrustedKey;
use crate::error::{codes, Result, ThreadsError};

pub const FORMAT: &str = "tamma-local-export-v1";
pub const FORMAT_VERSION: u64 = 1;

/// Archive limits (compressed, decompressed, per entry, entry count).
pub const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_EXPANDED_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 64;

/// Component kinds and their file names (`components/<kind>.json`).
pub const KINDS: &[&str] = &[
    "roles",
    "prompt_overrides",
    "conventions",
    "documents",
    "workflows",
    "budgets",
    "action_policies",
    "events",
    "providers",
    "settings",
];

/// A verified archive, ready to commit.
#[derive(Debug, Clone)]
pub struct Verified {
    pub export_id: String,
    pub created_at: String,
    pub manifest: Value,
    pub manifest_sha256: String,
    pub archive_sha256: String,
    pub key_id: String,
    /// kind → items (source order).
    pub components: BTreeMap<String, Vec<Value>>,
}

fn fail(code: &str, msg: impl Into<String>) -> ThreadsError {
    ThreadsError::invalid_coded(code, msg)
}

fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// The bytes the exporter signs: canonical JSON of the manifest without `signature`.
pub fn signing_payload(manifest: &Value) -> Vec<u8> {
    let mut m = manifest.clone();
    if let Some(o) = m.as_object_mut() {
        o.remove("signature");
    }
    tamma_workflows::canonical::canonical_json(&m).into_bytes()
}

fn allowed_path(p: &str) -> bool {
    if p == "manifest.json" {
        return true;
    }
    p.strip_prefix("components/")
        .and_then(|f| f.strip_suffix(".json"))
        .is_some_and(|k| KINDS.contains(&k))
}

/// Reads every entry into memory under the limits; rejects unsafe entries.
fn stage(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    let gz = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(gz.take(MAX_EXPANDED_BYTES + 1));
    // `entries` reads nothing yet; it fails only when the reader has moved past position 0,
    // and this archive was just created. Bad bytes surface from each entry below.
    let entries = archive
        .entries()
        .expect("a fresh tar archive lists its entries");
    let mut out = BTreeMap::new();
    let mut total: u64 = 0;
    for entry in entries {
        let mut entry =
            entry.map_err(|_| fail(codes::IMPORT_ARCHIVE, "archive entry is unreadable"))?;
        if out.len() >= MAX_ENTRIES {
            return Err(fail(
                codes::IMPORT_ARCHIVE,
                format!("archive has more than {MAX_ENTRIES} entries"),
            ));
        }
        let kind = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(|_| {
                fail(
                    codes::IMPORT_ARCHIVE,
                    "archive entry path is not valid UTF-8",
                )
            })?
            .into_owned();
        let path = safe_path(&raw_path)?;
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err(fail(
                codes::IMPORT_ARCHIVE,
                "archive contains a link or special file",
            ));
        }
        if !allowed_path(&path) {
            return Err(fail(
                codes::IMPORT_ARCHIVE,
                "archive contains an unexpected entry",
            ));
        }
        let size = entry.header().size().unwrap_or(u64::MAX);
        if size > MAX_ENTRY_BYTES {
            return Err(fail(
                codes::IMPORT_ARCHIVE,
                "archive entry exceeds the size limit",
            ));
        }
        total = total.saturating_add(size);
        if total > MAX_EXPANDED_BYTES {
            return Err(fail(
                codes::IMPORT_ARCHIVE,
                "archive expands beyond the size limit",
            ));
        }
        let mut buf = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        (&mut entry)
            .take(MAX_ENTRY_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|_| fail(codes::IMPORT_ARCHIVE, "archive entry is truncated"))?;
        if u64::try_from(buf.len()).unwrap_or(u64::MAX) != size {
            return Err(fail(
                codes::IMPORT_ARCHIVE,
                "archive entry size does not match its header",
            ));
        }
        if out.insert(path, buf).is_some() {
            return Err(fail(
                codes::IMPORT_ARCHIVE,
                "archive contains a duplicate entry",
            ));
        }
    }
    Ok(out)
}

fn safe_path(p: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => parts.push(
                s.to_str()
                    .ok_or_else(|| {
                        fail(
                            codes::IMPORT_ARCHIVE,
                            "archive entry path is not valid UTF-8",
                        )
                    })?
                    .to_owned(),
            ),
            Component::CurDir => {}
            _ => {
                return Err(fail(
                    codes::IMPORT_ARCHIVE,
                    "archive entry path escapes the archive root",
                ))
            }
        }
    }
    if parts.is_empty() {
        return Err(fail(
            codes::IMPORT_ARCHIVE,
            "archive entry has an empty path",
        ));
    }
    Ok(parts.join("/"))
}

fn is_slug(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':'))
        && !s.contains("..")
        && !s.starts_with('/')
}

/// Verifies `bytes` against the trusted keys. Errors carry a stable `IMPORT.*` code.
pub fn verify(bytes: &[u8], trusted: &[TrustedKey]) -> Result<Verified> {
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_ARCHIVE_BYTES {
        return Err(fail(
            codes::IMPORT_ARCHIVE,
            "archive exceeds the size limit",
        ));
    }
    let archive_sha256 = sha256_hex(bytes);
    let files = stage(bytes)?;
    let manifest_bytes = files
        .get("manifest.json")
        .ok_or_else(|| fail(codes::IMPORT_FORMAT, "archive has no manifest.json"))?;
    let manifest: Value = serde_json::from_slice(manifest_bytes)
        .map_err(|_| fail(codes::IMPORT_FORMAT, "manifest.json is not valid JSON"))?;
    if manifest["format"].as_str() != Some(FORMAT)
        || manifest["format_version"].as_u64() != Some(FORMAT_VERSION)
    {
        return Err(fail(
            codes::IMPORT_FORMAT,
            format!("only {FORMAT} (format_version {FORMAT_VERSION}) archives are supported"),
        ));
    }
    let export_id = manifest["export_id"]
        .as_str()
        .filter(|s| is_slug(s, 128))
        .ok_or_else(|| {
            fail(
                codes::IMPORT_SCHEMA,
                "manifest export_id is missing or malformed",
            )
        })?
        .to_owned();
    let created_at = manifest["created_at"]
        .as_str()
        .unwrap_or_default()
        .to_owned();

    // Signature: trusted key, declared digest and Ed25519 verification (strict).
    let sig = &manifest["signature"];
    if sig["algorithm"].as_str() != Some("ed25519") {
        return Err(fail(
            codes::IMPORT_SIGNATURE,
            "manifest signature must be ed25519",
        ));
    }
    let key_id = sig["key_id"].as_str().unwrap_or_default().to_owned();
    let key = trusted.iter().find(|k| k.key_id == key_id).ok_or_else(|| {
        fail(
            codes::IMPORT_UNTRUSTED,
            "the archive was signed by a key that is not trusted",
        )
    })?;
    let payload = signing_payload(&manifest);
    let digest = format!("sha256:{}", sha256_hex(&payload));
    if sig["canonical_digest"].as_str() != Some(digest.as_str()) {
        return Err(fail(
            codes::IMPORT_SIGNATURE,
            "manifest digest does not match its signature block",
        ));
    }
    let sig_bytes = sig["value"]
        .as_str()
        .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok())
        .and_then(|b| <[u8; 64]>::try_from(b.as_slice()).ok())
        .ok_or_else(|| fail(codes::IMPORT_SIGNATURE, "manifest signature is malformed"))?;
    let vk = VerifyingKey::from_bytes(&key.public_key).map_err(|_| {
        fail(
            codes::IMPORT_UNTRUSTED,
            "trusted key is not a valid ed25519 public key",
        )
    })?;
    vk.verify_strict(&payload, &Signature::from_bytes(&sig_bytes))
        .map_err(|_| {
            fail(
                codes::IMPORT_SIGNATURE,
                "manifest signature does not verify",
            )
        })?;

    // Components: every listed file present with matching size + hash, nothing unlisted.
    let listed = manifest["components"]
        .as_array()
        .ok_or_else(|| fail(codes::IMPORT_SCHEMA, "manifest components must be a list"))?;
    let mut seen = BTreeSet::new();
    let mut components = BTreeMap::new();
    for c in listed {
        let path = c["path"].as_str().unwrap_or_default();
        let kind = c["kind"].as_str().unwrap_or_default();
        if !KINDS.contains(&kind)
            || path != format!("components/{kind}.json")
            || !seen.insert(path.to_owned())
        {
            return Err(fail(
                codes::IMPORT_SCHEMA,
                "manifest lists an invalid or duplicate component",
            ));
        }
        let body = files.get(path).ok_or_else(|| {
            fail(
                codes::IMPORT_CHECKSUM,
                format!("component `{kind}` is missing from the archive"),
            )
        })?;
        if c["bytes"].as_u64() != u64::try_from(body.len()).ok()
            || c["sha256"].as_str() != Some(sha256_hex(body).as_str())
        {
            return Err(fail(
                codes::IMPORT_CHECKSUM,
                format!("component `{kind}` does not match its manifest checksum"),
            ));
        }
        if c["schema_version"].as_u64() != Some(1) {
            return Err(fail(
                codes::IMPORT_SCHEMA,
                format!("component `{kind}` has an unsupported schema version"),
            ));
        }
        let doc: Value = serde_json::from_slice(body).map_err(|_| {
            fail(
                codes::IMPORT_SCHEMA,
                format!("component `{kind}` is not valid JSON"),
            )
        })?;
        let items = doc["items"].as_array().cloned().ok_or_else(|| {
            fail(
                codes::IMPORT_SCHEMA,
                format!("component `{kind}` has no items list"),
            )
        })?;
        if c["entities"].as_u64() != u64::try_from(items.len()).ok() {
            return Err(fail(
                codes::IMPORT_CHECKSUM,
                format!("component `{kind}` entity count does not match"),
            ));
        }
        components.insert(kind.to_owned(), items);
    }
    if files
        .keys()
        .any(|f| f != "manifest.json" && !seen.contains(f))
    {
        return Err(fail(
            codes::IMPORT_CHECKSUM,
            "archive contains a component the manifest does not list",
        ));
    }
    validate_schemas(&components)?;
    let hits = secret_scan(&components);
    if !hits.is_empty() {
        return Err(fail(
            codes::IMPORT_SECRET,
            "archive contains credential material; secrets are never imported (re-authorize instead)",
        )
        .with_detail(json!({"findings": hits})));
    }
    validate_lineage(&components)?;
    Ok(Verified {
        export_id,
        created_at,
        manifest_sha256: sha256_hex(manifest_bytes),
        manifest,
        archive_sha256,
        key_id,
        components,
    })
}

fn require_str<'a>(item: &'a Value, field: &str, kind: &str, i: usize) -> Result<&'a str> {
    item[field]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 64 * 1024)
        .ok_or_else(|| {
            fail(
                codes::IMPORT_SCHEMA,
                format!("{kind}[{i}].{field} is required"),
            )
        })
}

fn validate_schemas(c: &BTreeMap<String, Vec<Value>>) -> Result<()> {
    for (kind, items) in c {
        let mut ids = BTreeSet::new();
        for (i, item) in items.iter().enumerate() {
            if !item.is_object() {
                return Err(fail(
                    codes::IMPORT_SCHEMA,
                    format!("{kind}[{i}] must be an object"),
                ));
            }
            let id = require_str(item, "id", kind, i)?;
            if !is_slug(id, 128) || !ids.insert(id.to_owned()) {
                return Err(fail(
                    codes::IMPORT_COLLISION,
                    format!("{kind}[{i}].id is malformed or duplicated"),
                ));
            }
            match kind.as_str() {
                "roles" => {
                    require_str(item, "display_name", kind, i)?;
                    if !id.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'
                    }) {
                        return Err(fail(
                            codes::IMPORT_SCHEMA,
                            format!("roles[{i}].id must be a lowercase slug"),
                        ));
                    }
                }
                "prompt_overrides" | "conventions" => {
                    require_str(item, "body", kind, i)?;
                }
                "documents" => {
                    let ty = require_str(item, "type", kind, i)?;
                    if tamma_workflows::documents::DocumentTypeKey::parse(ty).is_err() {
                        return Err(fail(
                            codes::IMPORT_SCHEMA,
                            format!("documents[{i}].type is not a canonical document type"),
                        ));
                    }
                    require_str(item, "title", kind, i)?;
                }
                "workflows" => {
                    if !item["definition"].is_object() {
                        return Err(fail(
                            codes::IMPORT_SCHEMA,
                            format!("workflows[{i}].definition must be an object"),
                        ));
                    }
                }
                "budgets" => {
                    require_str(item, "scope", kind, i)?;
                    if !item["limit_usd"]
                        .as_f64()
                        .is_some_and(|v| v.is_finite() && v >= 0.0)
                    {
                        return Err(fail(
                            codes::IMPORT_SCHEMA,
                            format!("budgets[{i}].limit_usd must be a non-negative number"),
                        ));
                    }
                }
                "action_policies" => {
                    let key = require_str(item, "action_key", kind, i)?;
                    let decision = require_str(item, "decision", kind, i)?;
                    if !tamma_workflows::governance::is_action_key(key)
                        || !matches!(decision, "automated" | "human" | "denied")
                    {
                        return Err(fail(
                            codes::IMPORT_SCHEMA,
                            format!("action_policies[{i}] is malformed"),
                        ));
                    }
                }
                "events" => {
                    let ty = require_str(item, "type", kind, i)?;
                    if tamma_core::EventType::parse(ty).is_err()
                        || !item["sequence"].as_u64().is_some_and(|s| s > 0)
                        || require_str(item, "occurred_at", kind, i).is_err()
                    {
                        return Err(fail(
                            codes::IMPORT_SCHEMA,
                            format!("events[{i}] is malformed"),
                        ));
                    }
                }
                "providers" => {
                    require_str(item, "integration_kind", kind, i)?;
                    require_str(item, "display_name", kind, i)?;
                }
                "settings" => {
                    require_str(item, "key", kind, i)?;
                }
                _ => {}
            }
        }
    }
    if let Some(events) = c.get("events") {
        let mut last = 0;
        for e in events {
            let s = e["sequence"].as_u64().unwrap_or(0);
            if s <= last {
                return Err(fail(
                    codes::IMPORT_SCHEMA,
                    "historic events must have strictly increasing sequences",
                ));
            }
            last = s;
        }
    }
    Ok(())
}

/// Every in-archive reference (document parents, workflow roles) must resolve.
fn validate_lineage(c: &BTreeMap<String, Vec<Value>>) -> Result<()> {
    let docs: BTreeSet<&str> = c
        .get("documents")
        .into_iter()
        .flatten()
        .filter_map(|d| d["id"].as_str())
        .collect();
    for d in c.get("documents").into_iter().flatten() {
        for field in ["parent_id", "supersedes"] {
            if let Some(p) = d[field].as_str() {
                if !docs.contains(p) {
                    return Err(fail(
                        codes::IMPORT_LINEAGE,
                        format!("document references a missing {field}"),
                    ));
                }
            }
        }
    }
    let roles: BTreeSet<&str> = c
        .get("roles")
        .into_iter()
        .flatten()
        .filter_map(|d| d["id"].as_str())
        .collect();
    let builtin = crate::config::builtin::document();
    for w in c.get("workflows").into_iter().flatten() {
        for s in w["definition"]["stages"].as_array().into_iter().flatten() {
            if let Some(r) = s["role"].as_str() {
                let known = roles.contains(r)
                    || builtin["roles"].get(r).is_some()
                    || builtin["config"]["aliases"].get(r).is_some();
                if !known {
                    return Err(fail(
                        codes::IMPORT_LINEAGE,
                        "workflow references a role the archive does not define",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Key names that would carry credentials (references ending in `_ref` are fine).
fn is_secret_key(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    if k.ends_with("_ref")
        || k.ends_with("_refs")
        || k == "secret_requirements"
        || k == "token_budget"
    {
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
        "cookie",
        "authorization",
    ]
    .iter()
    .any(|s| k == *s || k.ends_with(&format!("_{s}")))
}

/// High-signal credential prefixes followed by a long opaque run.
fn secret_category(s: &str) -> Option<&'static str> {
    if s.contains("PRIVATE KEY-----") {
        return Some("private_key");
    }
    const PREFIXES: &[(&str, &str)] = &[
        (concat!("sk", "-ant-"), "api_key"),
        (concat!("sk", "-proj-"), "api_key"),
        ("sk-", "api_key"),
        ("ghp_", "forge_token"),
        ("gho_", "forge_token"),
        ("ghs_", "forge_token"),
        ("github_pat_", "forge_token"),
        ("glpat-", "forge_token"),
        ("xoxb-", "chat_token"),
        ("xoxp-", "chat_token"),
        (concat!("lin", "_api_"), "tracker_token"),
        ("AKIA", "cloud_key"),
        ("AIza", "cloud_key"),
    ];
    for (prefix, cat) in PREFIXES {
        let mut rest = s;
        while let Some(i) = rest.find(prefix) {
            let tail = &rest[i + prefix.len()..];
            let run = tail
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                .count();
            if run >= 16 {
                return Some(cat);
            }
            rest = &rest[i + prefix.len()..];
        }
    }
    None
}

fn scan(v: &Value, path: &str, out: &mut Vec<Value>) {
    match v {
        Value::Object(o) => {
            for (k, c) in o {
                let p = format!("{path}.{k}");
                let carries_value = matches!(c, Value::String(s) if !s.is_empty()) || c.is_number();
                if is_secret_key(k) && carries_value {
                    out.push(json!({"path": p, "category": "credential_field"}));
                } else {
                    scan(c, &p, out);
                }
            }
        }
        Value::Array(a) => {
            for (i, c) in a.iter().enumerate() {
                scan(c, &format!("{path}[{i}]"), out);
            }
        }
        Value::String(s) => {
            if let Some(cat) = secret_category(s) {
                out.push(json!({"path": path, "category": cat}));
            }
        }
        _ => {}
    }
}

/// Paths and categories of credential material (values are never echoed).
pub fn secret_scan(c: &BTreeMap<String, Vec<Value>>) -> Vec<Value> {
    let mut out = Vec::new();
    for (kind, items) in c {
        for (i, item) in items.iter().enumerate() {
            scan(item, &format!("{kind}[{i}]"), &mut out);
        }
    }
    out.truncate(50);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_flag_opaque_tokens_only() {
        assert_eq!(secret_category("plain prose about tokens"), None);
        assert_eq!(secret_category("use the sk- prefix"), None);
        assert_eq!(
            secret_category(&format!(
                "key {}",
                concat!("gh", "p_").to_owned() + &"A".repeat(24)
            )),
            Some("forge_token")
        );
        assert!(is_secret_key("api_key"));
        assert!(is_secret_key("github_access_token"));
        assert!(!is_secret_key("token_ref"));
        assert!(!is_secret_key("secret_requirements"));
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        assert!(safe_path(Path::new("../x")).is_err());
        assert!(safe_path(Path::new("/etc/x")).is_err());
        assert_eq!(
            safe_path(Path::new("./components/roles.json"))
                .ok()
                .as_deref(),
            Some("components/roles.json")
        );
        assert!(allowed_path("components/roles.json"));
        assert!(!allowed_path("components/other.json"));
    }
}
