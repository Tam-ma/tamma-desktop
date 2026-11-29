//! Publication manifest policy: NFC relative paths, MIME allowlist and Lawh bounds.

use std::collections::BTreeSet;

use unicode_normalization::UnicodeNormalization;

use crate::error::{LawhError, Result};

/// Lawh v1 bounds.
pub const MAX_FILES: usize = 500;
pub const MAX_VERSION_BYTES: u64 = 100 * 1024 * 1024;
pub const MAX_FILE_BYTES: u64 = 25 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 512;
/// Reserved for the viewer (bridge script, lightbox): artifacts may never shadow it.
pub const RESERVED_PREFIX: &str = "_lawh/";

/// Normalizes one manifest path (NFC, `/`-separated, relative, no traversal).
pub fn normalize_path(raw: &str) -> Result<String> {
    let bad = |why: &str| LawhError::coded_invalid("LAWH.PATH.INVALID", format!("path {why}"));
    let nfc: String = raw.nfc().collect();
    if nfc.is_empty() || nfc.len() > MAX_PATH_BYTES {
        return Err(bad("must be 1..=512 bytes"));
    }
    if nfc.starts_with('/') || nfc.contains('\\') || nfc.contains(':') {
        return Err(bad("must be relative and use '/' separators"));
    }
    if nfc.chars().any(|c| c.is_control() || c == '\u{feff}') {
        return Err(bad("contains control characters"));
    }
    for seg in nfc.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(bad("contains an empty, '.' or '..' segment"));
        }
        if seg.trim() != seg || seg.ends_with('.') {
            return Err(bad("segments cannot start/end with spaces or end with '.'"));
        }
    }
    if nfc.to_lowercase().starts_with(RESERVED_PREFIX) {
        return Err(bad("uses the reserved viewer prefix"));
    }
    Ok(nfc)
}

/// Infers the MIME type from the allowlisted extension.
pub fn mime_for(path: &str) -> Result<&'static str> {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "txt" | "md" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        _ => {
            return Err(LawhError::coded_invalid(
                "LAWH.MIME.REJECTED",
                "file type is not on the allowlist",
            ))
        }
    };
    Ok(mime)
}

/// One declared manifest entry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileDecl {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// A validated manifest entry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NormFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub mime: String,
}

/// Validates a whole manifest against bounds, duplicates and the entry document.
pub fn validate_manifest(files: &[FileDecl]) -> Result<Vec<NormFile>> {
    if files.is_empty() || files.len() > MAX_FILES {
        return Err(LawhError::coded_invalid(
            "LAWH.BOUNDS.FILES",
            format!("a version holds 1..={MAX_FILES} files"),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut total: u64 = 0;
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let path = normalize_path(&f.path)?;
        // Case-insensitive duplicates would collide on case-insensitive file systems.
        if !seen.insert(path.to_lowercase()) {
            return Err(LawhError::coded_invalid(
                "LAWH.PATH.DUPLICATE",
                "duplicate normalized path",
            ));
        }
        if f.size > MAX_FILE_BYTES {
            return Err(LawhError::coded_invalid(
                "LAWH.BOUNDS.FILE_SIZE",
                "a file exceeds 25 MB",
            ));
        }
        total = total.saturating_add(f.size);
        if total > MAX_VERSION_BYTES {
            return Err(LawhError::coded_invalid(
                "LAWH.BOUNDS.VERSION_SIZE",
                "a version exceeds 100 MB",
            ));
        }
        if f.sha256.len() != 64 || !f.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(LawhError::invalid("sha256 must be 64 hex characters"));
        }
        let mime = mime_for(&path)?;
        out.push(NormFile {
            path,
            size: f.size,
            sha256: f.sha256.to_ascii_lowercase(),
            mime: mime.to_owned(),
        });
    }
    if !out.iter().any(|f| f.path == "index.html") {
        return Err(LawhError::coded_invalid(
            "LAWH.MANIFEST.ENTRY",
            "a version needs an index.html entry document",
        ));
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traversal_and_reserved_paths_are_rejected() {
        for bad in [
            "../x.html",
            "a/../b.html",
            "/abs.html",
            "a\\b.html",
            "C:x.html",
            "_lawh/bridge.js",
            "_LAWH/x.js",
            "a//b.html",
            "./a.html",
            "a\u{0}.html",
        ] {
            assert!(normalize_path(bad).is_err(), "{bad:?}");
        }
        // NFC: decomposed é becomes composed.
        assert_eq!(
            normalize_path("cafe\u{301}.html").unwrap(),
            "caf\u{e9}.html"
        );
    }

    #[test]
    fn duplicates_bounds_and_mime() {
        let f = |p: &str, size| FileDecl {
            path: p.into(),
            size,
            sha256: "a".repeat(64),
        };
        assert!(validate_manifest(&[f("index.html", 1), f("INDEX.html", 1)]).is_err());
        assert!(validate_manifest(&[
            f("index.html", 1),
            f("cafe\u{301}.css", 1),
            f("caf\u{e9}.css", 1)
        ])
        .is_err());
        assert!(validate_manifest(&[f("index.html", MAX_FILE_BYTES + 1)]).is_err());
        assert!(validate_manifest(&[f("index.html", 1), f("x.exe", 1)]).is_err());
        assert!(validate_manifest(&[f("a.html", 1)]).is_err());
        let many: Vec<_> = (0..=MAX_FILES)
            .map(|i| f(&format!("f{i}.txt"), 1))
            .collect();
        assert!(validate_manifest(&many).is_err());
        let big: Vec<_> = (0..5)
            .map(|i| f(&format!("f{i}.png"), MAX_FILE_BYTES))
            .collect();
        assert_eq!(
            validate_manifest(&big).unwrap_err().code,
            "LAWH.BOUNDS.VERSION_SIZE"
        );
        assert!(validate_manifest(&[f("index.html", 1)]).is_ok());
    }
}
