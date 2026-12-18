//! The files that define what a project's check command does: a `make test` is the Makefile's
//! `test` target, `cargo test` builds with `Cargo.toml` and `build.rs`, `npm test` is a
//! `package.json` script. When one of these changes, the command runs different code, so a
//! command confirmed before is confirmed again (and a change that edits one proves nothing).

use std::path::Path;

/// A program as named in a command, without folders and without a Windows launcher
/// extension: `npm.cmd`, `C:\…\npm.CMD` and `npm` are all `npm`.
pub fn program_name(program: &str) -> String {
    let base = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    for ext in [".cmd", ".bat", ".exe", ".ps1"] {
        if let Some(stem) = base.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    base
}

/// Package managers that run `package.json` scripts.
pub const PACKAGE_MANAGERS: &[&str] = &["npm", "pnpm", "yarn", "bun"];

/// Files in the project (relative paths, `/`-separated) whose content decides what `argv`
/// runs, by its program. A name ending in `/` matches that file name in any folder
/// (`conftest.py` anywhere). `package.json` is listed for the package managers; its
/// scripts are what matters there.
pub fn definition_files(argv: &[String]) -> &'static [&'static str] {
    let Some(program) = argv.first() else {
        return &[];
    };
    let name = program_name(program);
    // `python -m pytest` is pytest.
    let name = if matches!(name.as_str(), "python" | "python3" | "py")
        && argv.get(1).map(String::as_str) == Some("-m")
    {
        argv.get(2).map_or(name, |m| program_name(m))
    } else {
        name
    };
    match name.as_str() {
        "npm" | "pnpm" | "yarn" | "bun" | "npx" => &[
            "package.json",
            "pnpm-workspace.yaml",
            ".npmrc",
            ".yarnrc",
            ".yarnrc.yml",
            ".pnp.cjs",
            ".pnp.mjs",
            ".pnpmfile.cjs",
            "bunfig.toml",
        ],
        "make" | "gmake" => &["Makefile", "makefile", "GNUmakefile"],
        "cargo" => &[
            "Cargo.toml",
            "build.rs",
            ".cargo/config.toml",
            ".cargo/config",
            "rust-toolchain",
            "rust-toolchain.toml",
        ],
        "tox" => &["tox.ini", "pyproject.toml", "setup.cfg"],
        "pytest" | "py.test" => &[
            "pyproject.toml",
            "pytest.ini",
            "setup.cfg",
            "tox.ini",
            "conftest.py/",
        ],
        "go" => &["go.mod", "go.work"],
        "deno" => &["deno.json", "deno.jsonc"],
        "mix" => &["mix.exs"],
        "gradle" | "gradlew" => &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
            "gradle.properties",
            "gradlew",
            "gradlew.bat",
        ],
        "mvn" | "mvnw" => &["pom.xml", "mvnw", "mvnw.cmd"],
        "swift" => &["Package.swift"],
        "bundle" | "rake" => &["Rakefile", "Gemfile"],
        _ => &[],
    }
}

/// Whether `file` (a changed path in the project, `/`-separated) is one of `definitions`.
pub fn is_definition(file: &str, definitions: &[&str]) -> bool {
    let file = file.trim_start_matches("./");
    definitions.iter().any(|d| match d.strip_suffix('/') {
        Some(name) => file == name || file.ends_with(&format!("/{name}")),
        None => file == *d,
    })
}

/// The project files the command's arguments name (`node test.js`, `./scripts/check.sh`):
/// relative paths that exist inside `repo`, never outside it.
pub fn named_files(repo: &Path, argv: &[String]) -> Vec<String> {
    let Ok(root) = std::fs::canonicalize(repo) else {
        return Vec::new();
    };
    argv.iter()
        .filter(|a| !a.starts_with('-') && !a.is_empty() && !Path::new(a.as_str()).is_absolute())
        .filter(|a| {
            std::fs::canonicalize(root.join(a)).is_ok_and(|p| p.starts_with(&root) && p.is_file())
        })
        .map(|a| a.trim_start_matches("./").replace('\\', "/"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn launchers_and_folders_name_the_same_program() {
        assert_eq!(program_name("npm.cmd"), "npm");
        assert_eq!(program_name(r"C:\Program Files\nodejs\NPM.CMD"), "npm");
        assert_eq!(program_name("/usr/bin/make"), "make");
        assert_eq!(program_name("bun"), "bun");
    }

    #[test]
    fn each_ecosystem_names_its_definition_files() {
        assert!(definition_files(&argv("npm.cmd test")).contains(&"package.json"));
        assert!(definition_files(&argv("pnpm run dev")).contains(&"pnpm-workspace.yaml"));
        assert!(definition_files(&argv("yarn dev")).contains(&".pnp.cjs"));
        assert!(definition_files(&argv("make test")).contains(&"Makefile"));
        assert!(definition_files(&argv("cargo test")).contains(&"build.rs"));
        assert!(definition_files(&argv("tox")).contains(&"tox.ini"));
        assert!(definition_files(&argv("python -m pytest")).contains(&"conftest.py/"));
        assert!(definition_files(&argv("gradle test")).contains(&"build.gradle.kts"));
        assert!(definition_files(&argv("mvn test")).contains(&"pom.xml"));
        assert!(definition_files(&argv("swift test")).contains(&"Package.swift"));
        assert!(definition_files(&argv("bundle exec rake test")).contains(&"Rakefile"));
        assert!(definition_files(&argv("deno test")).contains(&"deno.json"));
        assert!(definition_files(&argv("mix test")).contains(&"mix.exs"));
        assert!(is_definition("tests/unit/conftest.py", &["conftest.py/"]));
        assert!(is_definition(
            "Makefile",
            definition_files(&argv("make test"))
        ));
        assert!(!is_definition(
            "src/Makefile.rs",
            definition_files(&argv("make test"))
        ));
    }
}
