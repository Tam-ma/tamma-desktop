use super::*;

#[test]
fn browser_lookup_checks_each_supported_bundle_under_the_applications_directory() {
    let temp = tempfile::tempdir().unwrap();
    let apps = temp.path();
    assert!(chromium_in_applications(apps, &[]).is_none());
    for binary in [
        "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "Brave Browser.app/Contents/MacOS/Brave Browser",
        "Chromium.app/Contents/MacOS/Chromium",
        "Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
        "Google Chrome.app/Contents/MacOS/Google Chrome",
    ] {
        let path = apps.join(binary);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "fixture").unwrap();
        assert_eq!(chromium_in_applications(apps, &[]), Some(path));
        assert!(chromium_in_applications(apps, &[apps.to_owned()]).is_none());
    }
}

#[test]
fn aliases_cover_the_settings_catalog_and_choose_the_platform_binary_name() {
    let cases = [
        ("git", "git", "git"),
        ("NoDeJs", "node", "node"),
        ("npx", "npm", "npm"),
        ("gh", "gh", "gh"),
        ("pnpm", "pnpm", "pnpm"),
        ("yarn", "yarn", "yarn"),
        ("bun", "bun", "bun"),
        ("rustc", "cargo", "cargo"),
        ("py", "python", "python3"),
        ("uvx", "uv", "uv"),
        ("chrome", "chromium", "chromium"),
    ];
    assert_eq!(
        cases.iter().map(|case| case.1).collect::<Vec<_>>(),
        KNOWN_SYSTEM_TOOLS
    );
    for (alias, id, unix_name) in cases {
        let canonical = canonical_tool_id(alias).unwrap();
        assert_eq!(canonical, id);
        assert_eq!(default_binary_name(canonical, true), id);
        assert_eq!(default_binary_name(canonical, false), unix_name);
    }
}

#[test]
fn program_files_tools_reach_settings_when_windows_path_is_empty() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let env = vec![
        ("ProgramFiles".into(), base.display().to_string()),
        (
            "USERPROFILE".into(),
            base.join("home").display().to_string(),
        ),
    ];
    let cases = [
        ("gh", "GitHub CLI/gh.exe"),
        ("git", "Git/cmd/git.exe"),
        ("node", "nodejs/node.exe"),
        ("npm", "nodejs/npm.cmd"),
        (
            "chromium",
            "BraveSoftware/Brave-Browser/Application/brave.exe",
        ),
    ];
    for (_, rel) in cases {
        let path = base.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "fixture").unwrap();
    }
    let ids: Vec<_> = cases.iter().map(|c| c.0).collect();
    for ((id, rel), row) in cases.iter().zip(detect_system_tools_in_env(
        &ids,
        &env,
        &excluded_roots(&env),
        true,
        false,
    )) {
        assert_eq!(row.id, *id);
        assert!(row.installed);
        assert_eq!(
            std::path::PathBuf::from(row.binary_path.unwrap()),
            base.join(rel)
        );
        assert!(row.searched.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn path_fallbacks_expose_the_exact_python_browser_and_package_manager_to_settings() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let env = vec![("PATH".into(), temp.path().display().to_string())];
    for (id, program) in [
        ("python", "python3"),
        ("chromium", "chromium-browser"),
        ("yarn", "yarn"),
    ] {
        let executable = temp.path().join(program);
        std::fs::write(&executable, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let row = detect_system_tools_in_env(&[id], &env, &[], false, false)
            .pop()
            .unwrap();
        assert!(row.installed);
        assert_eq!(row.binary_path, Some(executable.display().to_string()));
    }
}

#[test]
fn bare_windows_names_follow_pathext_and_skip_other_files() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["node.COM", "node.exe", "node", "node.txt"] {
        std::fs::write(dir.path().join(name), b"fixture").unwrap();
    }
    let extensions = vec![".exe".into(), ".com".into()];
    for (name, ok) in [
        ("node.COM", true),
        ("node.exe", true),
        ("node", false),
        ("node.txt", false),
    ] {
        assert_eq!(
            is_executable_file(&dir.path().join(name), true, &extensions),
            ok,
            "{name}"
        );
    }
}
