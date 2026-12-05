//! Per-tenant, content-addressed, encrypted blob storage.
//!
//! Object keys are **only** ever built by [`object_key`] from canonical tenant coordinates —
//! `tenants/<tenantId>/blobs/<sha256>/<ulid>` — never from a caller-supplied storage key, and
//! the storage gateway ([`BlobStore::resolve`]) re-checks the tenant prefix independently of
//! any route check. There is no cross-tenant deduplication: identical bytes in two tenants are
//! two independent objects with independent random data keys.
//!
//! On-disk format (`LWB1`): `magic || u16 wrapped_len || wrapped_data_key || sealed_content`.
//! The data key is wrapped by the tenant `storageWrapKey`; both layers bind tenant, sha256 and
//! object id (plus a format version) as associated data, so swapping ciphertext between objects
//! or tenants fails authentication.

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use crate::crypto::{open, seal, sha256_hex, Key, TenantKeys};
use crate::error::{LawhError, Result};
use crate::ids::is_ulid;

const MAGIC: &[u8; 4] = b"LWB1";

fn check_tenant(tenant_id: &str) -> Result<()> {
    let ok = tenant_id.starts_with("tn_")
        && tenant_id.len() <= 64
        && tenant_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(LawhError::internal("invalid tenant coordinate"))
    }
}

fn check_sha(sha: &str) -> Result<()> {
    if sha.len() == 64
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(LawhError::internal("invalid sha256 coordinate"))
    }
}

/// The one place object keys are constructed.
pub fn object_key(tenant_id: &str, sha256: &str, object_id: &str) -> Result<String> {
    check_tenant(tenant_id)?;
    check_sha(sha256)?;
    if !is_ulid(object_id) {
        return Err(LawhError::internal("invalid object coordinate"));
    }
    Ok(format!("tenants/{tenant_id}/blobs/{sha256}/{object_id}"))
}

/// Staging key for an in-flight upload.
pub fn staging_key(tenant_id: &str, upload_id: &str, object_id: &str) -> Result<String> {
    check_tenant(tenant_id)?;
    crate::ids::check_id("upload_id", upload_id)?;
    if !is_ulid(object_id) {
        return Err(LawhError::internal("invalid object coordinate"));
    }
    Ok(format!(
        "tenants/{tenant_id}/staging/{upload_id}/{object_id}"
    ))
}

fn aad(kind: &str, tenant_id: &str, sha256: &str, object_id: &str) -> Vec<u8> {
    format!("lawh/{kind}/v1|{tenant_id}|{sha256}|{object_id}").into_bytes()
}

/// Encrypts plaintext for one object.
pub fn encrypt_object(
    keys: &TenantKeys,
    tenant_id: &str,
    sha256: &str,
    object_id: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let data_key = Key::random();
    let wrapped = seal(
        &keys.storage_wrap_key,
        &aad("blob-key", tenant_id, sha256, object_id),
        data_key.as_bytes(),
    )?;
    let body = seal(
        &data_key,
        &aad("blob", tenant_id, sha256, object_id),
        plaintext,
    )?;
    let wl = u16::try_from(wrapped.len())
        .expect("invariant: sealed 32-byte data key length fits in u16");
    let mut out = Vec::with_capacity(6 + wrapped.len() + body.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&wl.to_be_bytes());
    out.extend_from_slice(&wrapped);
    out.extend_from_slice(&body);
    Ok(out)
}

/// Decrypts and verifies plaintext SHA-256 against the coordinate.
pub fn decrypt_object(
    keys: &TenantKeys,
    tenant_id: &str,
    sha256: &str,
    object_id: &str,
    stored: &[u8],
) -> Result<Vec<u8>> {
    if stored.len() < 6 || &stored[..4] != MAGIC {
        return Err(LawhError::internal("unknown blob format"));
    }
    let wl = usize::from(u16::from_be_bytes([stored[4], stored[5]]));
    if stored.len() < 6 + wl {
        return Err(LawhError::internal("blob truncated"));
    }
    let raw_key = open(
        &keys.storage_wrap_key,
        &aad("blob-key", tenant_id, sha256, object_id),
        &stored[6..6 + wl],
    )?;
    let bytes: [u8; 32] = raw_key
        .try_into()
        .map_err(|_| LawhError::internal("data key length"))?;
    let plain = open(
        &Key::from_bytes(bytes),
        &aad("blob", tenant_id, sha256, object_id),
        &stored[6 + wl..],
    )?;
    if sha256_hex(&plain) != sha256 {
        return Err(LawhError::internal("blob digest mismatch"));
    }
    Ok(plain)
}

/// Filesystem-backed storage gateway rooted at a daemon-private directory.
#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
}

impl BlobStore {
    pub fn new(root: PathBuf) -> Result<BlobStore> {
        fs::create_dir_all(&root)?;
        restrict_dir(&root);
        Ok(BlobStore { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Gateway check: the key must lie under `tenants/<tenant_id>/` with no traversal.
    pub fn resolve(&self, tenant_id: &str, key: &str) -> Result<PathBuf> {
        check_tenant(tenant_id)?;
        let prefix = format!("tenants/{tenant_id}/");
        if !key.starts_with(&prefix) {
            return Err(LawhError::internal("storage key outside the tenant prefix"));
        }
        let rel = Path::new(key);
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(LawhError::internal("storage key is not canonical"));
        }
        Ok(self.root.join(rel))
    }

    /// Atomically writes an object (temp file + rename).
    pub fn put(&self, tenant_id: &str, key: &str, bytes: &[u8]) -> Result<()> {
        let path = self.resolve(tenant_id, key)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("tmp");
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn get(&self, tenant_id: &str, key: &str) -> Result<Vec<u8>> {
        let path = self.resolve(tenant_id, key)?;
        fs::read(path).map_err(|_| LawhError::not_found())
    }

    pub fn exists(&self, tenant_id: &str, key: &str) -> bool {
        self.resolve(tenant_id, key)
            .map(|p| p.is_file())
            .unwrap_or(false)
    }

    /// Moves a staged object to its final immutable key.
    pub fn promote(&self, tenant_id: &str, from: &str, to: &str) -> Result<()> {
        let src = self.resolve(tenant_id, from)?;
        let dst = self.resolve(tenant_id, to)?;
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(src, dst)?;
        Ok(())
    }

    /// Deletes one exact object (idempotent).
    pub fn delete(&self, tenant_id: &str, key: &str) -> Result<()> {
        let path = self.resolve(tenant_id, key)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if let Some(parent) = path.parent() {
            let _ = fs::remove_dir(parent);
        }
        Ok(())
    }

    /// Removes an upload's whole staging directory.
    pub fn remove_staging(&self, tenant_id: &str, upload_id: &str) -> Result<()> {
        crate::ids::check_id("upload_id", upload_id)?;
        let path = self.resolve(
            tenant_id,
            &format!("tenants/{tenant_id}/staging/{upload_id}"),
        )?;
        match fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Every final object key under one tenant prefix (reconciliation / GC).
    pub fn list_objects(&self, tenant_id: &str) -> Result<Vec<String>> {
        let base = self.resolve(tenant_id, &format!("tenants/{tenant_id}/blobs"))?;
        let mut out = Vec::new();
        let Ok(shas) = fs::read_dir(&base) else {
            return Ok(out);
        };
        for sha in shas.flatten() {
            let sha_name = sha.file_name().to_string_lossy().into_owned();
            let Ok(objs) = fs::read_dir(sha.path()) else {
                continue;
            };
            for obj in objs.flatten() {
                let name = obj.file_name().to_string_lossy().into_owned();
                if is_ulid(&name) {
                    out.push(format!("tenants/{tenant_id}/blobs/{sha_name}/{name}"));
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// Staging upload ids present on disk for one tenant.
    pub fn list_staging(&self, tenant_id: &str) -> Result<Vec<String>> {
        let base = self.resolve(tenant_id, &format!("tenants/{tenant_id}/staging"))?;
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir(base) {
            for e in entries.flatten() {
                out.push(e.file_name().to_string_lossy().into_owned());
            }
        }
        out.sort();
        Ok(out)
    }
}

#[cfg(unix)]
fn restrict_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::derive_tenant_keys;

    #[test]
    fn keys_are_canonical_and_gateway_enforces_prefix() {
        let sha = "a".repeat(64);
        let oid = crate::ids::ulid(1);
        assert_eq!(
            object_key("tn_a", &sha, &oid).unwrap(),
            format!("tenants/tn_a/blobs/{sha}/{oid}")
        );
        assert!(object_key("tn_a/../tn_b", &sha, &oid).is_err());
        assert!(object_key("tn_a", "../x", &oid).is_err());
        assert!(object_key("tn_a", &sha, "../../x").is_err());
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::new(dir.path().to_path_buf()).unwrap();
        assert!(store.resolve("tn_a", "tenants/tn_b/blobs/x").is_err());
        assert!(store.resolve("tn_a", "tenants/tn_a/../tn_b/x").is_err());
        assert!(store.resolve("tn_a", "tenants/tn_a/blobs/x").is_ok());
    }

    #[test]
    fn ciphertext_is_bound_to_tenant_and_object() {
        let seed = Key::from_bytes([1; 32]);
        let ka = derive_tenant_keys(&seed, "tn_a", 1);
        let kb = derive_tenant_keys(&Key::from_bytes([2; 32]), "tn_b", 1);
        let data = b"same bytes";
        let sha = sha256_hex(data);
        let (oa, ob) = (crate::ids::ulid(1), crate::ids::ulid(2));
        let ca = encrypt_object(&ka, "tn_a", &sha, &oa, data).unwrap();
        let cb = encrypt_object(&kb, "tn_b", &sha, &ob, data).unwrap();
        assert_ne!(ca, cb);
        assert_eq!(decrypt_object(&ka, "tn_a", &sha, &oa, &ca).unwrap(), data);
        let wrapped = seal(
            &ka.storage_wrap_key,
            &aad("blob-key", "tn_a", &sha, &oa),
            b"short",
        )
        .unwrap();
        let mut truncated = MAGIC.to_vec();
        truncated.extend_from_slice(&u16::try_from(wrapped.len()).unwrap().to_be_bytes());
        truncated.extend_from_slice(&wrapped);
        assert_eq!(
            decrypt_object(&ka, "tn_a", &sha, &oa, &truncated)
                .unwrap_err()
                .message,
            "data key length"
        );
        // Swapped ciphertext fails in both directions.
        assert!(decrypt_object(&ka, "tn_a", &sha, &oa, &cb).is_err());
        assert!(decrypt_object(&kb, "tn_b", &sha, &ob, &ca).is_err());
        // Moved to another object id in the same tenant also fails.
        assert!(decrypt_object(&ka, "tn_a", &sha, &ob, &ca).is_err());
    }
}
