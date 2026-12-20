//! tamma-decide's production code reads this process's environment only through
//! `matrix::host_disk` (`var_os`, `vars_os`), which a reader gone offline turns off and a test's
//! own environment (`host_disk::hermetic_env`) covers. The classifier itself reads only the
//! environment its context carries (`MatchContext::inherited_env`).
//!
//! Fails on a direct `std::env` read anywhere else in `src/`, outside test code: `#[cfg(test)]`
//! modules, inline or in their own file. `std::env::split_paths` and `join_paths` read nothing
//! and are allowed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use regex::Regex;

/// A direct read of this process's environment or of where it runs.
const READ: &str = r"\b(?:std::)?env::(?:var|var_os|vars|vars_os|current_dir|home_dir|temp_dir)\b";

/// The one file allowed to read it.
const HOST_DISK: &str = "matrix/host_disk.rs";

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// `text` without its comments and without each `#[cfg(test)]` item (a module or function and
/// its braces), and the files those items name with `#[cfg(test)] mod name;` (`tests.rs` or
/// `tests/mod.rs` beside it).
fn production_text(text: &str) -> (String, Vec<String>) {
    let no_comments: String = text
        .lines()
        .map(|l| match l.find("//") {
            Some(i) if !l[..i].contains('"') => &l[..i],
            _ => l,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = String::new();
    let mut test_files = Vec::new();
    let mut rest = no_comments.as_str();
    let test_mod = Regex::new(r"mod\s+(\w+)\s*$").unwrap();
    while let Some(i) = rest.find("#[cfg(test)]") {
        out.push_str(&rest[..i]);
        let after = &rest[i + "#[cfg(test)]".len()..];
        let semi = after.find(';');
        let brace = after.find('{');
        match (semi, brace) {
            (Some(s), b) if b.is_none_or(|b| s < b) => {
                if let Some(name) = test_mod.captures(after[..s].trim_end()) {
                    test_files.push(name[1].to_owned());
                }
                rest = &after[s + 1..];
            }
            (_, Some(b)) => {
                let mut depth = 0usize;
                let mut end = after.len();
                for (j, c) in after[b..].char_indices() {
                    match c {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = b + j + 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                rest = &after[end..];
            }
            _ => rest = "",
        }
    }
    out.push_str(rest);
    (out, test_files)
}

fn sites(src: &Path) -> Vec<String> {
    let read = Regex::new(READ).unwrap();
    let mut files = Vec::new();
    rust_files(src, &mut files);
    files.sort();
    let mut test_only: Vec<PathBuf> = Vec::new();
    let mut texts = Vec::new();
    for file in &files {
        let (text, test_mods) = production_text(&std::fs::read_to_string(file).unwrap());
        let dir = if file
            .file_name()
            .is_some_and(|n| n == "mod.rs" || n == "lib.rs")
        {
            file.parent().unwrap().to_path_buf()
        } else {
            file.with_extension("")
        };
        for name in test_mods {
            test_only.push(dir.join(format!("{name}.rs")));
            test_only.push(dir.join(name).join("mod.rs"));
        }
        texts.push((file.clone(), text));
    }
    let mut found = Vec::new();
    for (file, text) in texts {
        let rel = file
            .strip_prefix(src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel == HOST_DISK || test_only.contains(&file) {
            continue;
        }
        for (n, line) in text.lines().enumerate() {
            if read.is_match(line) {
                found.push(format!("{rel}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    found
}

#[test]
fn production_code_reads_the_environment_only_through_host_disk() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let found = sites(&src);
    assert!(
        found.is_empty(),
        "read the environment through matrix::host_disk (or the context's \
         InheritedEnv), not std::env:\n{}",
        found.join("\n")
    );
}

/// The scan finds a read in production code, skips one in test code, and allows
/// `split_paths`.
#[test]
fn the_scan_tells_production_reads_from_test_ones() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::create_dir_all(src.join("matrix")).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "fn a() { let _ = std::env::var_os(\"X\"); }\n\
         fn b() { let _ = std::env::split_paths(\"\"); }\n\
         // std::env::var(\"commented\")\n\
         #[cfg(test)]\nmod tests {\n    fn c() { let _ = std::env::var(\"Y\"); }\n}\n\
         #[cfg(test)]\nmod more;\n\
         fn d() { let _ = env::current_dir(); }\n",
    )
    .unwrap();
    std::fs::write(src.join("more.rs"), "fn e() { std::env::vars(); }\n").unwrap();
    std::fs::write(
        src.join("matrix/host_disk.rs"),
        "fn f() { std::env::var_os(\"Z\"); }\n",
    )
    .unwrap();
    let found = sites(src);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found[0].starts_with("lib.rs:1:"), "{found:?}");
    assert!(found[1].contains("current_dir"), "{found:?}");
}
