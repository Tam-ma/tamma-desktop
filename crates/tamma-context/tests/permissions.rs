//! Owner-only folders and files, tightening on open, and refusing another owner.
#![allow(clippy::unwrap_used)]

mod common;

use common::*;
use serde_json::json;
use tamma_context::ContextStore;

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::Path;
    use tamma_context::{ContextConfig, ContextError};

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for p in files(dir) {
            out.push(p.clone());
            if p.is_dir() {
                walk(&p, out);
            }
        }
    }

    /// A project with a sealed segment, a blob and a live segment.
    async fn populated(dir: &tempfile::TempDir) {
        let sealing = ContextConfig {
            seal_bytes: 1,
            ..quick()
        };
        let store = ContextStore::open_with(&ctx(dir), sealing).unwrap();
        store
            .submit_turn_output(out("p", "t", json!({ "text": big_text("perm", 5000) })))
            .await
            .unwrap();
        drop(store);
        let store = ContextStore::open_with(&ctx(dir), quick()).unwrap();
        store
            .submit_turn_output(out("p", "u", json!({ "text": "live" })))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn every_folder_is_0700_and_every_file_0600_whatever_the_umask() {
        let dir = tempfile::tempdir().unwrap();
        populated(&dir).await;
        let mut all = Vec::new();
        walk(&ctx(&dir), &mut all);
        let names: Vec<String> = all
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        for wanted in [".lock", "index.sqlite", "live", "sealed", "blobs", "tmp"] {
            assert!(names.iter().any(|n| n == wanted), "missing {wanted}");
        }
        assert!(names.iter().any(|n| n.ends_with(".seg")));
        assert!(names.iter().any(|n| n.ends_with(".zst")));
        assert_eq!(mode(&ctx(&dir)), 0o700);
        for p in &all {
            let want = if p.is_dir() { 0o700 } else { 0o600 };
            assert_eq!(mode(p), want, "{}", p.display());
        }
    }

    #[tokio::test]
    async fn looser_modes_are_tightened_on_open() {
        let dir = tempfile::tempdir().unwrap();
        populated(&dir).await;
        let project = project_path(&ctx(&dir), "p");
        let seg = live_seg(&ctx(&dir), "p", "u");
        for (p, m) in [(&ctx(&dir), 0o755), (&project, 0o777), (&seg, 0o644)] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        }
        let _store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        assert_eq!(mode(&ctx(&dir)), 0o700);
        assert_eq!(mode(&project), 0o700);
        assert_eq!(mode(&seg), 0o600);
    }

    #[tokio::test]
    async fn another_owner_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        populated(&dir).await;
        let mine = std::fs::metadata(ctx(&dir)).unwrap().uid();
        let config = ContextConfig {
            owner_uid: Some(mine + 1),
            ..quick()
        };
        let err = ContextStore::open_with(&ctx(&dir), config).unwrap_err();
        assert!(matches!(err, ContextError::UnsafeOwner(p) if p == ctx(&dir)));
        // The default owner is this process's effective uid, which owns everything here.
        ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    }

    #[tokio::test]
    async fn a_link_inside_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        populated(&dir).await;
        let link = project_path(&ctx(&dir), "p").join("elsewhere");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        let err = ContextStore::open_with(&ctx(&dir), quick()).unwrap_err();
        assert!(matches!(err, ContextError::Unsafe(p) if p == link));
    }

    #[tokio::test]
    async fn a_segment_swapped_for_a_link_after_open_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        store
            .submit_turn_output(out("p", "t", json!({ "text": "one" })))
            .await
            .unwrap();
        let seg = live_seg(&ctx(&dir), "p", "t");
        let target = dir.path().join("target");
        std::fs::write(&target, b"untouched").unwrap();
        std::fs::remove_file(&seg).unwrap();
        std::os::unix::fs::symlink(&target, &seg).unwrap();
        let err = store
            .submit_turn_output(out("p", "t", json!({ "text": "two" })))
            .await
            .unwrap_err();
        assert!(matches!(err, ContextError::Io(_)), "{err:?}");
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
    }
}

/// Windows: `context/` sits in the state root inside the user's profile and inherits its
/// owner-only access list (the rule `StateRoot` documents for `tamma.db`); B adds none of its
/// own. This checks the layout is created and usable there.
#[cfg(windows)]
#[tokio::test]
async fn windows_relies_on_the_profile_access_list() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let r = store
        .submit_turn_output(out("p", "t", json!({ "text": "win" })))
        .await
        .unwrap();
    assert_eq!(
        store.read(&r.context_ref()).await.unwrap().data["text"],
        "win"
    );
    let project = project_path(&ctx(&dir), "p");
    assert!(project.join("index.sqlite").is_file());
    assert!(project.join("tmp").is_dir());
    assert!(ctx(&dir).join(".lock").is_file());
}
