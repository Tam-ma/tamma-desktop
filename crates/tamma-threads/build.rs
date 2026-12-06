//! Embeds the vendored SaaS role+action prompt store (`prompts/roles/<role>/<action>.md`,
//! pinned by `prompts/saas-prompts.lock`) so the built-in config layer never reads files or the
//! network at runtime. Re-pin with `scripts/sync-saas-prompts.py sync <commit>`.
#![cfg_attr(test, allow(clippy::disallowed_types))]

use std::path::Path;

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let base = Path::new(&manifest).join("prompts");
    println!("cargo:rerun-if-changed={}", base.display());
    let roles = base.join("roles");
    println!("cargo:rerun-if-changed={}", roles.display());

    let mut entries = Vec::new();
    let mut role_dirs: Vec<_> = std::fs::read_dir(&roles)
        .expect("crates/tamma-threads/prompts/roles (run scripts/sync-saas-prompts.py)")
        .map(|e| e.expect("prompt dir entry").path())
        .filter(|p| p.is_dir())
        .collect();
    role_dirs.sort();
    for dir in role_dirs {
        println!("cargo:rerun-if-changed={}", dir.display());
        let role = dir
            .file_name()
            .expect("role name")
            .to_string_lossy()
            .into_owned();
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .expect("prompt role dir")
            .map(|e| e.expect("prompt file").path())
            .filter(|p| p.extension().is_some_and(|e| e == "md"))
            .collect();
        files.sort();
        for file in files {
            println!("cargo:rerun-if-changed={}", file.display());
            let action = file
                .file_stem()
                .expect("action name")
                .to_string_lossy()
                .into_owned();
            entries.push((role.clone(), action, file));
        }
    }

    let lock = std::fs::read_to_string(base.join("saas-prompts.lock")).expect("saas-prompts.lock");
    let commit = lock
        .lines()
        .find_map(|l| l.strip_prefix("commit = "))
        .map(|v| v.trim().trim_matches('"').to_owned())
        .expect("saas-prompts.lock commit");

    let mut out = String::new();
    out.push_str("/// The Tam-ma/tamma commit the vendored prompt store is pinned to.\n");
    out.push_str(&format!(
        "pub const SAAS_PROMPTS_COMMIT: &str = {commit:?};\n"
    ));
    out.push_str("/// `(wire role, action, body)`; `_system` is each role's system prompt.\n");
    out.push_str("pub const SAAS_PROMPTS: &[(&str, &str, &str)] = &[\n");
    for (role, action, file) in &entries {
        let path = file.display().to_string();
        out.push_str(&format!(
            "    ({role:?}, {action:?}, include_str!({path:?})),\n"
        ));
    }
    out.push_str("];\n");
    let dest = Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("saas_prompts.rs");
    std::fs::write(dest, out).expect("write saas_prompts.rs");
}
