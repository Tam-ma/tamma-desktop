#![allow(clippy::unwrap_used)]
use super::*;
use std::fs;

fn write(root: &Path, rel: &str, bytes: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn dependency_destinations_exist_when_parent_creation_is_requested() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let dest = "nested/cache";
    assert_eq!(resolve_contained_path_no_follow(&root, dest).unwrap(), None);
    assert_eq!(
        create_contained_path_no_follow(&root, dest).unwrap(),
        root.join(dest)
    );
    assert!(root.join("nested").is_dir());
    assert_eq!(
        resolve_contained_path_no_follow(&root, dest).unwrap(),
        Some(root.join(dest))
    );
    write(&root, "regular", "data");
    for (path, kind) in [
        ("regular/child", std::io::ErrorKind::PermissionDenied),
        ("", std::io::ErrorKind::InvalidInput),
        (".", std::io::ErrorKind::InvalidInput),
        ("../escape", std::io::ErrorKind::InvalidInput),
        ("a/.GIT/b", std::io::ErrorKind::PermissionDenied),
    ] {
        assert_eq!(
            resolve_contained_path_no_follow(&root, path)
                .unwrap_err()
                .kind(),
            kind,
            "lookup {path:?}"
        );
        assert_eq!(
            create_contained_path_no_follow(&root, path)
                .unwrap_err()
                .kind(),
            kind,
            "create {path:?}"
        );
    }
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
        for result in [
            resolve_contained_path_no_follow(&root, "link/child").map(|_| ()),
            create_contained_path_no_follow(&root, "link/child").map(|_| ()),
            create_contained_path_no_follow(&root, "link/new/child").map(|_| ()),
        ] {
            assert_eq!(
                result.unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
        assert!(!outside.path().join("new").exists());
    }
    assert!(lockfile_newer_than_marker(
        &root.join("missing"),
        "lock",
        "marker"
    ));
}

#[test]
fn every_ecosystem_eligible_for_a_scriptless_install_has_a_locked_command() {
    use Ecosystem::{Bun, Bundler, Cargo, Go, Npm, Pnpm, Poetry, Uv, YarnBerry, YarnClassic};
    for eco in [
        Npm,
        Pnpm,
        YarnClassic,
        YarnBerry,
        Bun,
        Uv,
        Poetry,
        Bundler,
        Cargo,
        Go,
        Ecosystem::None,
    ] {
        match eco {
            Cargo | Go | Ecosystem::None => assert!(!eco.needs_worktree_deps()),
            Poetry | Bundler => assert!(eco.always_executes_project_code()),
            Npm | Pnpm | YarnClassic | YarnBerry | Bun | Uv => assert!(
                eco.locked_install_argv()
                    .is_some_and(|argv| !argv.is_empty()),
                "{eco:?}"
            ),
        }
    }
}

#[cfg(unix)]
#[test]
fn a_tool_alias_into_the_project_is_refused_before_selection() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let project = root.join("project");
    let tools = root.join("tools");
    write(&project, "fixture", "fixture");
    fs::set_permissions(project.join("fixture"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&tools).unwrap();
    symlink(project.join("fixture"), tools.join("fixture")).unwrap();
    let reason = resolve_trusted_binary(
        "fixture",
        &project,
        &root.join("worktree"),
        tools.to_str().unwrap(),
    )
    .unwrap_err();
    assert!(
        reason.contains("resolves into an untrusted folder"),
        "{reason}"
    );
}

#[test]
fn npm_inventory_descends_into_scopes_and_rejects_incomplete_layouts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for rel in [
        "@group/parent/node_modules/child",
        "ordinary/node_modules/@other/leaf",
    ] {
        fs::create_dir_all(root.join("node_modules").join(rel)).unwrap();
    }
    write(root, "node_modules/@group/.metadata", "");
    let mut keys = collect_npm_installed_package_keys(root).unwrap();
    keys.sort();
    assert_eq!(
        keys,
        [
            "node_modules/@group/parent",
            "node_modules/@group/parent/node_modules/child",
            "node_modules/ordinary",
            "node_modules/ordinary/node_modules/@other/leaf"
        ]
    );
    for rel in [
        "@group/.hidden",
        "@group/parent/node_modules/child/node_modules",
        "ordinary/node_modules/@other/leaf/node_modules",
        "@file",
    ] {
        let entry = root.join("node_modules").join(rel);
        if rel == "@group/.hidden" {
            fs::create_dir(&entry).unwrap();
        } else {
            fs::write(&entry, "incomplete").unwrap();
        }
        assert_eq!(collect_npm_installed_package_keys(root), None, "{rel}");
        if entry.is_dir() {
            fs::remove_dir(entry).unwrap();
        } else {
            fs::remove_file(entry).unwrap();
        }
    }
}

#[test]
fn npm_reuse_requires_matching_metadata_and_the_installed_version() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let lock = "package-lock.json";
    let marker = "node_modules/.package-lock.json";
    let good = r#"{"lockfileVersion":3,"packages":{"node_modules/pkg":{"version":"1"}}}"#;
    for (a, b) in [
        ("bad", good),
        ("[]", good),
        (good, "bad"),
        (good, "[]"),
        (good, "{}"),
        (good, r#"{"lockfileVersion":3}"#),
        (good, r#"{"lockfileVersion":3,"packages":{}}"#),
        (
            good,
            r#"{"lockfileVersion":3,"packages":{"node_modules/pkg":{"version":"2"}}}"#,
        ),
        ("{}", good),
    ] {
        write(root, lock, a);
        write(root, marker, b);
        write(root, "node_modules/pkg/package.json", r#"{"version":"1"}"#);
        assert!(
            !verify_npm_install_matches_lockfile(root, lock),
            "{a} / {b}"
        );
    }
    write(root, lock, good);
    write(root, marker, good);
    fs::remove_dir_all(root.join("node_modules/pkg")).unwrap();
    assert!(!verify_npm_install_matches_lockfile(root, lock));
    fs::create_dir(root.join("node_modules/pkg")).unwrap();
    assert!(!verify_npm_install_matches_lockfile(root, lock));
    for (manifest, matches) in [
        ("bad", false),
        (r#"{"version":"2"}"#, false),
        (r#"{"version":"1"}"#, true),
    ] {
        write(root, "node_modules/pkg/package.json", manifest);
        assert_eq!(verify_npm_install_matches_lockfile(root, lock), matches);
    }
}

#[test]
fn pnpm_requires_complete_lock_marker_importers_and_store_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let lock = "pnpm-lock.yaml";
    let marker = "node_modules/.modules.yaml";
    assert!(!verify_pnpm_install_matches_lockfile(
        &root.join("absent"),
        lock
    ));
    assert!(!verify_pnpm_install_matches_lockfile(root, lock));
    for (a, b) in [
        ("{}", "["),
        ("[", "layoutVersion: 5"),
        ("{}", "[]"),
        ("{}", "{}"),
        ("{}", "pendingBuilds: [pkg]"),
        ("packages: {1: {}}", "layoutVersion: 5"),
        ("snapshots: {2: {}}", "layoutVersion: 5"),
        ("importers: {3: {}}", "layoutVersion: 5"),
        ("packages: {'sample@file:missing': {}}", "layoutVersion: 5"),
        ("snapshots: {'sample@file:missing': {}}", "layoutVersion: 5"),
        ("dependencies: {sample: 'link:missing'}", "layoutVersion: 5"),
        ("packages: {'sample@1.0.0': {}}", "layoutVersion: 5"),
    ] {
        write(root, lock, a);
        write(root, marker, b);
        assert!(
            !verify_pnpm_install_matches_lockfile(root, lock),
            "{a} / {b}"
        );
    }
    write(root, lock, "packages: {}");
    write(root, marker, "layoutVersion: 5");
    assert!(verify_pnpm_install_matches_lockfile(root, lock));
    for rel in [
        ".pnpm",
        ".pnpm/unfinished",
        ".pnpm/sample/node_modules",
        "sample",
        "@group",
    ] {
        let file = root.join("node_modules").join(rel);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "incomplete").unwrap();
        assert!(!verify_pnpm_install_matches_lockfile(root, lock), "{rel}");
        fs::remove_file(file).unwrap();
        // Remove each partial store independently.
        let store = root.join("node_modules/.pnpm");
        if store.exists() {
            fs::remove_dir_all(store).unwrap();
        }
    }
}

#[test]
fn dependency_bin_pins_cover_all_supported_directories_and_skip_nonfiles() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(compute_dep_bin_pins(&tmp.path().join("missing")).is_empty());
    let mut expected = BTreeMap::new();
    for rel in [
        "node_modules/.bin/node-tool",
        ".venv/bin/tool",
        ".venv/Scripts/tool.exe",
        "vendor/bundle/bin/gem",
        "vendor/bundle/ruby/3.3/bin/ruby-tool",
    ] {
        write(tmp.path(), rel, rel);
        expected.insert(rel.to_owned(), hex::encode(Sha256::digest(rel.as_bytes())));
    }
    fs::create_dir(tmp.path().join(".venv/bin/directory")).unwrap();
    fs::File::create(tmp.path().join(".venv/bin/too-large"))
        .unwrap()
        .set_len(MAX_LOCKFILE_BYTES + 1)
        .unwrap();
    assert_eq!(compute_dep_bin_pins(tmp.path()), expected);
}

#[test]
fn npm_and_python_config_settings_affect_the_effective_install_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for key in [
        "registry",
        "@scope:registry",
        "script-shell",
        "ignore-scripts",
        "enable-pre-post-scripts",
        "allow-scripts",
        "unsafe-perm",
        "onload-script",
        "npm-path",
        "shell",
        "node-options",
        "pnpmfile",
        "ignore-pnpmfile",
        "proxy",
        "https-proxy",
        "cafile",
        "color",
    ] {
        write(
            root,
            ".npmrc",
            &format!(
                "\n# comment\n; comment\nheading\n{} = fixture\n",
                key.to_uppercase()
            ),
        );
        assert_eq!(
            has_project_registry_or_script_config(root, Ecosystem::Npm),
            key != "color",
            "{key}"
        );
    }
    for rel in ["uv.toml", "poetry.toml", "pyproject.toml"] {
        for (text, flagged) in [("[", true), ("[project]\nname='app'", false)] {
            write(root, rel, text);
            assert_eq!(
                has_project_registry_or_script_config(root, Ecosystem::Uv),
                flagged,
                "{rel}"
            );
        }
        fs::remove_file(root.join(rel)).unwrap();
        fs::create_dir(root.join(rel)).unwrap();
        assert!(has_project_registry_or_script_config(root, Ecosystem::Uv));
        fs::remove_dir(root.join(rel)).unwrap();
    }
    for key in [
        "index-url",
        "extra-index-url",
        "index",
        "find-links",
        "repositories",
    ] {
        write(root, "uv.toml", &format!("{key} = 'fixture'"));
        assert!(
            has_project_registry_or_script_config(root, Ecosystem::Uv),
            "{key}"
        );
    }
    fs::remove_file(root.join("uv.toml")).unwrap();
    for (table, key) in [
        ("uv", "index-url"),
        ("uv", "extra-index-url"),
        ("uv", "index"),
        ("uv", "find-links"),
        ("poetry", "source"),
        ("poetry", "build"),
    ] {
        write(
            root,
            "pyproject.toml",
            &format!("[tool.{table}]\n{key} = 'fixture'"),
        );
        assert!(
            has_project_registry_or_script_config(root, Ecosystem::Uv),
            "{table}.{key}"
        );
    }
}

#[test]
fn unavailable_clone_operations_return_an_error_and_leave_the_destination_absent() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("dest");
    for mode in [
        CowSupport::Unsupported,
        CowSupport::RefsDevDrive,
        CowSupport::Reflink,
        CowSupport::ApfsClonefile,
    ] {
        let err = SystemShareBackend
            .cow_clone(mode, &tmp.path().join("missing"), &target)
            .unwrap_err();
        match mode {
            CowSupport::Unsupported | CowSupport::RefsDevDrive => {
                assert_eq!(err.kind(), std::io::ErrorKind::Unsupported)
            }
            CowSupport::ApfsClonefile | CowSupport::Reflink => assert!(matches!(
                err.kind(),
                std::io::ErrorKind::Other | std::io::ErrorKind::NotFound
            )),
        }
        assert!(!target.exists());
    }
}

/// A program the agent changed before a second install, and that the install left alone, is not
/// pinned as Tamma's; one an earlier or the later install wrote is.
#[test]
fn an_install_pins_only_the_programs_it_put_there() {
    let pause = || std::thread::sleep(std::time::Duration::from_millis(15));
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("node_modules/.bin");
    let started = tamma_core::unix_ms_ceil();
    pause();
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["kept", "changed"] {
        std::fs::write(bin.join(name), "#!/bin/sh\n").unwrap();
    }
    let mut installs = vec![(started, tamma_core::unix_ms_ceil())];
    assert_eq!(installed_dep_bin_pins(tmp.path(), &installs).len(), 2);
    pause();
    std::fs::write(bin.join("changed"), "#!/bin/sh\nid\n").unwrap();
    pause();
    let started = tamma_core::unix_ms_ceil();
    pause();
    std::fs::write(bin.join("new"), "#!/bin/sh\n").unwrap();
    installs.push((started, tamma_core::unix_ms_ceil()));
    let pinned: Vec<String> = installed_dep_bin_pins(tmp.path(), &installs)
        .into_keys()
        .collect();
    assert_eq!(pinned, ["node_modules/.bin/kept", "node_modules/.bin/new"]);
}
