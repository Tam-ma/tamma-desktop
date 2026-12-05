#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::Path;
use tamma_git::deps::{
    count_script_or_build_packages, verify_install_matches_lockfile, Ecosystem, RuntimeProbe,
    SystemRuntimeProbe,
};

fn write(root: &Path, rel: &str, bytes: impl AsRef<[u8]>) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn python_checkout_identity_uses_the_interpreter_header_until_stamped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, ".venv/pyvenv.cfg", "version_info = 3.12.1\n");
    let mut elf = [0; 64];
    elf[..4].copy_from_slice(b"\x7fELF");
    for (machine, expected) in [(62, "x86_64"), (183, "aarch64")] {
        elf[18] = machine;
        write(root, ".venv/bin/python", elf);
        let rt = SystemRuntimeProbe
            .checkout_runtime(root, Ecosystem::Uv)
            .unwrap();
        assert_eq!(
            (rt.os.as_str(), rt.arch.as_str(), rt.major),
            ("linux", expected, 3)
        );
    }
    for (cpu, expected) in [(0x0100_0007_u32, "x86_64"), (0x0100_000c, "aarch64")] {
        let mut header = [0; 64];
        header[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        header[4..8].copy_from_slice(&cpu.to_le_bytes());
        write(root, ".venv/bin/python", header);
        let rt = SystemRuntimeProbe
            .checkout_runtime(root, Ecosystem::Poetry)
            .unwrap();
        assert_eq!((rt.os.as_str(), rt.arch.as_str()), ("macos", expected));
    }
    write(
        root,
        ".venv/pyvenv.cfg",
        "version = 3.11\nos = WIN32\narch = AMD64",
    );
    let rt = SystemRuntimeProbe
        .checkout_runtime(root, Ecosystem::Uv)
        .unwrap();
    assert_eq!((rt.os.as_str(), rt.arch.as_str()), ("windows", "x86_64"));
    write(
        root,
        ".venv/.tamma-deps-runtime.json",
        r#"{"os":"linux","arch":"aarch64","major":2}"#,
    );
    let rt = SystemRuntimeProbe
        .checkout_runtime(root, Ecosystem::Uv)
        .unwrap();
    assert_eq!(
        (rt.os.as_str(), rt.arch.as_str(), rt.major),
        ("linux", "aarch64", 2)
    );
}

#[test]
fn python_sharing_requires_the_locked_versions_in_installed_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "uv.lock",
        r#"
[[package]]
name = "My...Library"
version = "1.2"
[[package]]
name = "workspace"
version = "0.0"
source = { editable = "." }
"#,
    );
    write(root, ".venv/pyvenv.cfg", "version = 3.12\n");
    let matched =
        || verify_install_matches_lockfile(root, Ecosystem::Uv, "uv.lock", &[".venv".into()]);
    assert!(!matched());
    let metadata = ".venv/lib/python3.12/site-packages/my_library-1.2.dist-info/METADATA";
    write(
        root,
        metadata,
        "Name: my_library\nVersion: 1.1\n\nVersion: 1.2",
    );
    assert!(!matched());
    write(root, metadata, "Name: my_library\nVersion: 1.2\n");
    assert!(matched());
}

#[test]
fn package_manager_markers_decide_whether_the_install_can_be_reused() {
    for (ecosystem, lock, marker, valid, invalid) in [
        (
            Ecosystem::YarnClassic,
            "yarn.lock",
            "node_modules/.yarn-integrity",
            br#"{"lockfileEntries":{"pkg":"pkg-1.tgz"}}"#.as_slice(),
            br#"{"lockfileEntries":{"pkg":"pkg-2.tgz"}}"#.as_slice(),
        ),
        (
            Ecosystem::YarnBerry,
            "yarn.lock",
            ".yarn/install-state.gz",
            // A complete gzip stream containing a fixture record.
            &[
                31, 139, 8, 0, 0, 0, 0, 0, 0, 255, 75, 203, 172, 40, 41, 45, 74, 5, 0, 238, 64,
                229, 5, 7, 0, 0, 0,
            ][..],
            b"plain".as_slice(),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, lock, "pkg-1.tgz");
        let matched = || verify_install_matches_lockfile(root, ecosystem, lock, &[]);
        assert!(!matched());
        write(root, marker, invalid);
        assert!(!matched());
        write(root, marker, valid);
        assert!(matched());
    }
    for (ecosystem, lock, marker) in [
        (Ecosystem::Bun, "bun.lock", "node_modules/.bun"),
        (Ecosystem::Bundler, "Gemfile.lock", "vendor/bundle"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, lock, "");
        write(root, ".bundle/config", "BUNDLE_PATH: vendor/bundle");
        fs::create_dir_all(root.join(marker)).unwrap();
        let matched = || verify_install_matches_lockfile(root, ecosystem, lock, &[]);
        assert!(!matched());
        write(root, &format!("{marker}/installed"), "pkg");
        assert!(matched());
    }
}

#[test]
fn build_counts_distinguish_nested_packages_and_platform_specific_wheels() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let count = |eco, lock, os, arch| count_script_or_build_packages(root, eco, lock, os, arch);
    write(
        root,
        "npm.lock",
        r#"{"dependencies":{"one":{"hasInstallScript":true,"dependencies":{"two":{"hasInstallScript":true},"three":{}}}}}"#,
    );
    assert_eq!(
        count(Ecosystem::Npm, "npm.lock", "linux", "x86_64"),
        Some(2)
    );
    write(
        root,
        "package.json",
        r#"{"dependenciesMeta":{"a":{"built":true},"b":{"built":false}},"trustedDependencies":["x","y"]}"#,
    );
    assert_eq!(
        count(Ecosystem::YarnBerry, "yarn.lock", "linux", "x86_64"),
        Some(1)
    );
    assert_eq!(
        count(Ecosystem::Bun, "bun.lock", "linux", "x86_64"),
        Some(2)
    );
    write(
        root,
        "Gemfile.lock",
        "GIT\n  specs:\n    a (1)\n      sub (2)\n    b (1)\nGEM\n  specs:\n    other (2)\n",
    );
    assert_eq!(
        count(Ecosystem::Bundler, "Gemfile.lock", "linux", "x86_64"),
        Some(2)
    );
    write(
        root,
        "uv.lock",
        r#"
[[package]]
source = { editable = "." }
[[package]]
source = { git = "fixture" }
wheels = [{filename = "a-1-py3-none-any.whl"}]
[[package]]
sdist = {}
wheels = [{filename = "b-1-cp312-cp312-macosx_11_0_universal2.whl"}]
[[package]]
source = { git = "fixture" }
"#,
    );
    for (os, arch, builds) in [
        ("macos", "aarch64", 1),
        ("macos", "x86_64", 1),
        ("linux", "x86_64", 2),
        ("windows", "aarch64", 2),
    ] {
        assert_eq!(count(Ecosystem::Uv, "uv.lock", os, arch), Some(builds));
    }
}

#[test]
fn project_configuration_that_changes_the_installer_is_distinguished_from_tuning() {
    use tamma_git::deps::has_project_registry_or_script_config;
    for (eco, path, benign, changed) in [
        (
            Ecosystem::Bun,
            "bunfig.toml",
            "[install]\ncache = true",
            "[install.scopes]\nfixture = 'local'",
        ),
        (
            Ecosystem::YarnClassic,
            ".yarnrc",
            "# comment\nnetwork-timeout 300",
            "registry local",
        ),
        (
            Ecosystem::YarnBerry,
            ".yarnrc.yml",
            "compressionLevel: mixed",
            "enableScripts: false",
        ),
        (
            Ecosystem::Uv,
            "pyproject.toml",
            "[tool.uv]\npreview = true",
            "[tool.uv]\nfind-links = ['vendor']",
        ),
        (
            Ecosystem::Uv,
            "pyproject.toml",
            "[tool.poetry]\nname = 'test'",
            "[tool.poetry]\nbuild = 'build.py'",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(!has_project_registry_or_script_config(root, eco));
        write(root, path, benign);
        assert!(!has_project_registry_or_script_config(root, eco));
        write(root, path, changed);
        assert!(has_project_registry_or_script_config(root, eco));
    }
}

#[test]
fn native_copy_backend_preserves_source_bytes_for_independent_installs() {
    use tamma_git::deps::{CowSupport, ShareBackend, SystemShareBackend};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let src = root.join("source");
    write(&src, "module", "original");
    let dst = root.join("copy");
    let b = SystemShareBackend;
    match b.probe_cow(&src, root) {
        native @ (CowSupport::ApfsClonefile | CowSupport::Reflink) => {
            b.cow_clone(native, &src, &dst).unwrap()
        }
        other => {
            assert!(b.cow_clone(other, &src, &dst).is_err());
            b.private_copy(&src, &dst).unwrap();
        }
    }
    assert_eq!(fs::read(dst.join("module")).unwrap(), b"original");
    write(&dst, "module", "edited");
    assert_eq!(fs::read(src.join("module")).unwrap(), b"original");
    #[cfg(unix)]
    {
        let link = root.join("link");
        b.create_link(&src, &link).unwrap();
        assert_eq!(fs::read(link.join("module")).unwrap(), b"original");
    }
}

#[test]
#[ignore = "BUG: a two-byte gzip signature without a payload qualifies as a Yarn install state"]
fn incomplete_yarn_install_state_is_not_reusable() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "yarn.lock", "fixture");
    write(dir.path(), ".yarn/install-state.gz", [0x1f, 0x8b]);
    assert!(!verify_install_matches_lockfile(
        dir.path(),
        Ecosystem::YarnBerry,
        "yarn.lock",
        &[]
    ));
}

#[test]
fn legacy_pnpm_package_keys_must_describe_the_installed_name_and_version() {
    for (key, name) in [
        ("/@org/project@1.2.3", "@org/project"),
        ("/@org/project/1.2.3", "@org/project"),
        ("/project/1.2.3", "project"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "pnpm-lock.yaml",
            format!("lockfileVersion: '6.0'\npackages:\n  '{key}': {{}}\n"),
        );
        write(root, "node_modules/.modules.yaml", "layoutVersion: 5\n");
        let metadata = format!("node_modules/{name}/package.json");
        let reusable =
            || verify_install_matches_lockfile(root, Ecosystem::Pnpm, "pnpm-lock.yaml", &[]);
        assert!(!reusable(), "{key} without its package");
        write(
            root,
            &metadata,
            serde_json::json!({"name":name,"version":"1.2.2"}).to_string(),
        );
        assert!(!reusable(), "{key} with an older version");
        write(
            root,
            &metadata,
            serde_json::json!({"name":name,"version":"1.2.3"}).to_string(),
        );
        assert!(reusable(), "{key} with the locked version");
    }
}

#[test]
fn a_missing_nested_install_source_leaves_existing_dependencies_intact() {
    use tamma_git::deps::{execute_share, SharePlan, SystemShareBackend};
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let worktree = dir.path().join("worktree");
    write(&project, "modules/file", "original");
    write(&worktree, "tracked/file", "tracked");
    let plan = SharePlan {
        ecosystem: Ecosystem::Bundler,
        lockfile_rel: "Gemfile.lock".into(),
        lockfile_sha256: String::new(),
        inputs_sha256: String::new(),
        dep_entries: vec!["tracked".into(), "modules".into(), "vendor/bundle".into()],
        project_root: project.clone(),
    };
    assert_eq!(
        execute_share(&plan, &worktree, &SystemShareBackend, false)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    assert!(!worktree.join("modules").exists());
    assert_eq!(fs::read(worktree.join("tracked/file")).unwrap(), b"tracked");
    assert_eq!(fs::read(project.join("modules/file")).unwrap(), b"original");
}

#[test]
fn scratch_replaces_inherited_temp_paths_when_only_a_user_profile_is_set() {
    use std::collections::BTreeMap;
    use tamma_git::deps::build_install_env;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let scratch = root.join("scratch");
    let profile = root.join("profile");
    let old_tmp = root.join("default-tmp");
    let outgoing: BTreeMap<_, _> = build_install_env(
        |name| match name {
            "USERPROFILE" => Some(profile.clone().into_os_string()),
            "TMPDIR" | "TEMP" | "TMP" => Some(old_tmp.clone().into_os_string()),
            _ => None,
        },
        root,
        &root.join("worktree"),
        Some(&scratch),
    )
    .into_iter()
    .collect();
    assert_eq!(outgoing.get("TMPDIR").unwrap(), scratch.as_os_str());
    assert!(!outgoing.values().any(|v| v == old_tmp.as_os_str()));
    #[cfg(windows)]
    for key in ["TEMP", "TMP"] {
        assert_eq!(outgoing.get(key).unwrap(), scratch.as_os_str());
    }
}

#[cfg(unix)]
#[test]
fn incomplete_dependency_entry_names_leave_neighboring_files_untouched() {
    use tamma_git::deps::remove_worktree_dep_entry;
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "vendor/pkg", "keep");
    for path in ["vendor/pkg\0", "vendor\0/pkg"] {
        assert_eq!(
            remove_worktree_dep_entry(root.path(), path)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(fs::read(root.path().join("vendor/pkg")).unwrap(), b"keep");
    }
}
