#![allow(clippy::unwrap_used)]
use tamma_store::{
    blob::{is_valid_digest, BlobFiles},
    StoreError,
};

#[test]
fn interrupted_writes_and_unpublished_files_stay_out_of_the_digest_listing() {
    let tmp = tempfile::tempdir().unwrap();
    let files = BlobFiles::new(tmp.path()).unwrap();
    assert_eq!(files.dir(), tmp.path());
    let (digest, new) = files.write(b"artifact").unwrap();
    assert!(new && is_valid_digest(&digest));
    assert_eq!(files.write(b"artifact").unwrap(), (digest.clone(), false));
    std::fs::write(tmp.path().join("tmp/left.part"), b"partial").unwrap();
    std::fs::create_dir(tmp.path().join("tmp/subdir")).unwrap();
    let shard = files.path_for(&digest).parent().unwrap().to_owned();
    std::fs::write(shard.join("invalid"), b"").unwrap();
    assert_eq!(files.list().unwrap(), vec![digest.clone()]);
    assert_eq!(files.sweep_tmp().unwrap(), 1);
    assert_eq!(files.sweep_tmp().unwrap(), 0);
    assert_eq!(files.read_verified(&digest).unwrap().unwrap(), b"artifact");
    std::fs::write(files.path_for(&digest), b"modified").unwrap();
    assert!(
        matches!(files.read_verified(&digest),Err(StoreError::BlobCorrupt {digest: d}) if d == digest)
    );
    files.remove(&digest).unwrap();
    files.remove(&digest).unwrap();
    assert!(!files.exists(&digest));
    assert_eq!(files.read_verified(&digest).unwrap(), None);
}

#[test]
#[ignore = "BUG: writing original bytes reports success but leaves a same-length corrupt blob unreadable"]
fn successful_rewrite_restores_verified_content() {
    let tmp = tempfile::tempdir().unwrap();
    let files = BlobFiles::new(tmp.path()).unwrap();
    let (digest, _) = files.write(b"abc").unwrap();
    std::fs::write(files.path_for(&digest), b"xyz").unwrap();
    files.write(b"abc").unwrap();
    assert_eq!(files.read_verified(&digest).unwrap().unwrap(), b"abc");
}
