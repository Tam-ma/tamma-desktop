//! A program the project built in this run, run by its path (`target/debug/app`,
//! `.build/debug/x`, `./a.out`): the app running, as `cargo run` runs it, so a local run
//! (`shell.run.local`) and no question at the default dial. Accepted definition (#1117): a file
//! git does not track, under one of the project's build-output folders (or `a.out` where the
//! command runs), modified after the run started, and a compiled program (ELF, Mach-O or PE),
//! never a script. The run's start is when its scratch folder was made. Anything else run by
//! a path the rules cannot read goes to the person.

use std::path::{Component, Path};

/// The folders build tools write their programs to, as the first folder of the path.
const BUILD_DIRS: &[&str] = &[
    "target",
    ".build",
    "build",
    "dist",
    "out",
    "bin",
    "obj",
    "zig-out",
    "_build",
    "cmake-build-debug",
    "cmake-build-release",
];

/// Whether `head`, a file's first bytes, starts a compiled program: ELF, Mach-O (thin or fat)
/// or a Windows PE.
fn compiled(head: &[u8]) -> bool {
    const MAGIC: &[&[u8]] = &[
        b"\x7fELF",
        b"\xfe\xed\xfa\xce",
        b"\xfe\xed\xfa\xcf",
        b"\xce\xfa\xed\xfe",
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
        b"MZ",
    ];
    MAGIC.iter().any(|m| head.starts_with(m))
}

/// Whether `program`, as the command spells it, names a program built in this run under
/// `cwd`, inside the run folder `run_root`, whose scratch folder is `scratch`.
pub(crate) fn built_in_this_run(
    program: &str,
    cwd: &Path,
    run_root: &Path,
    scratch: Option<&Path>,
    env: &super::inherited_env::InheritedEnv,
) -> bool {
    let rel = program.strip_prefix("./").unwrap_or(program);
    let path = Path::new(rel);
    if rel.is_empty()
        || program.starts_with(['/', '~', '\\'])
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return false;
    }
    let mut parts = path.components();
    let first = parts.next().and_then(|c| c.as_os_str().to_str());
    let in_build_dir = first.is_some_and(|f| BUILD_DIRS.contains(&f)) && parts.next().is_some();
    // A dependency's program installed during the run (`build/node_modules/esbuild/bin/esbuild`)
    // is not one the project built.
    if !in_build_dir && rel != "a.out"
        || super::CommandMap::builtin_ref().in_dependency_folder(path)
    {
        return false;
    }
    let full = cwd.join(path);
    if !full.starts_with(run_root) {
        return false;
    }
    let Some(started) = scratch
        .and_then(|s| super::host_disk::metadata(s).ok())
        .and_then(|m| m.created().ok())
    else {
        return false;
    };
    let Ok(meta) = super::host_disk::symlink_metadata(&full) else {
        return false;
    };
    if !meta.is_file() || !meta.modified().is_ok_and(|m| m >= started) {
        return false;
    }
    if !super::host_disk::read_head(&full, 4).is_ok_and(|h| compiled(&h)) {
        return false;
    }
    // Tracked by git, it is the project's own file, not this run's build: unknown counts as
    // tracked.
    match super::tracked::tracked_files(cwd, env) {
        Some(tracked) => !tracked
            .iter()
            .any(|t| Path::new(t) == path || t.as_str() == rel),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::unwrap_used)]
    fn only_an_untracked_compiled_program_newer_than_the_run_counts() {
        let root = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(root.path()).unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin/tracked"), b"\x7fELF....").unwrap();
        git(&["add", "bin/tracked"]);
        let scratch = tempfile::tempdir().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::write(root.join("target/debug/app"), b"\x7fELF....").unwrap();
        std::fs::write(root.join("target/debug/run.sh"), b"#!/bin/sh\nid\n").unwrap();
        std::fs::write(root.join("a.out"), b"\xcf\xfa\xed\xfe....").unwrap();
        std::fs::write(root.join("tool"), b"\x7fELF....").unwrap();
        std::fs::write(root.join("bin/tracked"), b"\x7fELF..2.").unwrap();
        let env = super::super::inherited_env::InheritedEnv::empty_known();
        let built = |p: &str| built_in_this_run(p, &root, &root, Some(scratch.path()), &env);
        assert!(built("target/debug/app"));
        assert!(built("./target/debug/app"));
        assert!(built("./a.out"));
        assert!(!built("target/debug/run.sh"), "a script");
        assert!(!built("./tool"), "not a build folder");
        assert!(!built("bin/tracked"), "tracked by git");
        assert!(!built("target/debug/missing"));
        assert!(!built("../x/target/debug/app"));
        assert!(!built("/usr/bin/true"));
        // A scratch folder made after the program: built before this run.
        let later = tempfile::tempdir().unwrap();
        assert!(!built_in_this_run(
            "target/debug/app",
            &root,
            &root,
            Some(later.path()),
            &env
        ));
        assert!(!built_in_this_run(
            "target/debug/app",
            &root,
            &root,
            None,
            &env
        ));
    }
}
