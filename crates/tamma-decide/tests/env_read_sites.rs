//! tamma-decide's production code reads this process's environment only through
//! `matrix::host_disk` (`var_os`, `vars_os`), which a reader gone offline turns off and a test's
//! own environment (`host_disk::hermetic_env`) covers. The matcher reads the environment its context
//! carries (`MatchContext::inherited_env`); the env floor still reads this process's through
//! `host_disk` (#950).
//!
//! Fails on a direct `std::env` read anywhere else in `src/`, outside test code: `#[cfg(test)]`
//! modules, inline or in their own file. `std::env::split_paths` and `join_paths` read nothing
//! and are allowed. A read imported by name (`use std::env::{var_os}`, `use std::env::*`, or the
//! module under another name) is found at the import and at each call after it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use regex::Regex;

/// A direct read of this process's environment or of where it runs.
const READ: &str = r"\b(?:std::)?env::(?:var|var_os|vars|vars_os|current_dir|home_dir|temp_dir)\b";

/// The one file allowed to read it.
const HOST_DISK: &str = "matrix/host_disk.rs";

/// The names this process's environment is read by.
const READ_NAMES: &[&str] = &[
    "var",
    "var_os",
    "vars",
    "vars_os",
    "current_dir",
    "home_dir",
    "temp_dir",
];

/// What a file's `use` statements bring in from `std::env`.
struct Imports {
    /// The (0-based) lines of imports that name a read, or all of `std::env` (`*`).
    lines: Vec<usize>,
    /// A call of a read by the name it was imported as: bare (`var_os(…)`), or through an alias
    /// of the module (`e::var_os`).
    bare: Option<Regex>,
}

fn imported_reads(text: &str) -> Imports {
    let use_stmt = Regex::new(r"\buse\s+(?:::)?std\s*::[^;]*;").unwrap();
    let env_items = Regex::new(r"\benv\s*::\s*(\{[^}]*\}|\*)").unwrap();
    let alias = Regex::new(r"\benv\s+as\s+(\w+)").unwrap();
    let self_alias = Regex::new(r"\bself\s+as\s+(\w+)").unwrap();
    let line_of = |at: usize| text[..at].matches('\n').count();
    let mut lines = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for stmt in use_stmt.find_iter(text) {
        for cap in env_items.captures_iter(stmt.as_str()) {
            let items = &cap[1];
            // `use std::env::{self as e}`: the module under another name.
            for a in self_alias.captures_iter(items) {
                let module = regex::escape(&a[1]);
                names.extend(READ_NAMES.iter().map(|n| format!("{module}::{n}")));
            }
            let imported: Vec<&str> = if items == "*" {
                READ_NAMES.to_vec()
            } else {
                items
                    .trim_matches(['{', '}'])
                    .split(',')
                    .map(|i| i.split_whitespace().next().unwrap_or(""))
                    .filter(|i| READ_NAMES.contains(i))
                    .collect()
            };
            if !imported.is_empty() {
                lines.push(line_of(stmt.start() + cap.get(0).unwrap().start()));
                names.extend(imported.iter().map(|n| (*n).to_owned()));
            }
        }
        for cap in alias.captures_iter(stmt.as_str()) {
            let module = regex::escape(&cap[1]);
            names.extend(READ_NAMES.iter().map(|n| format!("{module}::{n}")));
        }
    }
    let bare = (!names.is_empty())
        .then(|| Regex::new(&format!(r"(?:^|[^\w.:])(?:{})\s*\(", names.join("|"))).unwrap());
    Imports { lines, bare }
}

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
                let end = b + item_len(&after[b..]);
                rest = &after[end..];
            }
            _ => rest = "",
        }
    }
    out.push_str(rest);
    (out, test_files)
}

/// The length of the braced item at the start of `text` (which starts with `{`), up to its
/// closing brace: braces inside strings, raw strings, chars and `/* … */` comments don't count.
fn item_len(text: &str) -> usize {
    let t: Vec<(usize, char)> = text.char_indices().collect();
    let at = |i: usize| t.get(i).map(|&(_, c)| c);
    let mut depth = 0usize;
    let mut i = 0;
    while let Some(c) = at(i) {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return t[i].0 + 1;
                }
            }
            '/' if at(i + 1) == Some('*') => {
                // A block comment, which may hold others: up to its own `*/`.
                let mut comments = 0usize;
                while let Some(c) = at(i) {
                    if c == '/' && at(i + 1) == Some('*') {
                        comments += 1;
                        i += 1;
                    } else if c == '*' && at(i + 1) == Some('/') {
                        comments -= 1;
                        i += 1;
                        if comments == 0 {
                            break;
                        }
                    }
                    i += 1;
                }
            }
            '"' => {
                // A string: up to the next quote that isn't escaped.
                i += 1;
                while let Some(c) = at(i) {
                    match c {
                        '\\' => i += 1,
                        '"' => break,
                        _ => {}
                    }
                    i += 1;
                }
            }
            'r' if !at(i.wrapping_sub(1)).is_some_and(|p| p.is_alphanumeric() || p == '_')
                && matches!(at(i + 1), Some('#' | '"')) =>
            {
                // A raw string: `r#"…"#` ends at a quote followed by as many `#`.
                let mut hashes = 0;
                while at(i + 1 + hashes) == Some('#') {
                    hashes += 1;
                }
                if at(i + 1 + hashes) == Some('"') {
                    i += 2 + hashes;
                    while let Some(c) = at(i) {
                        if c == '"' && (1..=hashes).all(|h| at(i + h) == Some('#')) {
                            i += hashes;
                            break;
                        }
                        i += 1;
                    }
                }
            }
            // A char (`'{'`, `'\''`), not a lifetime (`'a`).
            '\'' if at(i + 1) == Some('\\') => {
                i += 2;
                while at(i).is_some_and(|c| c != '\'') {
                    i += 1;
                }
            }
            '\'' if at(i + 2) == Some('\'') => i += 2,
            _ => {}
        }
        i += 1;
    }
    text.len()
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
        let imports = imported_reads(&text);
        let lines: Vec<&str> = text.lines().collect();
        for (n, line) in lines.iter().enumerate() {
            if read.is_match(line)
                || imports.lines.contains(&n)
                || imports.bare.as_ref().is_some_and(|r| r.is_match(line))
            {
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

/// A read imported by name (`use std::env::{var_os}`, `use std::env::*`, `use std::env as e`)
/// is found at the import and at each bare call after it.
#[test]
fn the_scan_finds_reads_imported_by_name() {
    for (text, want) in [
        (
            "use std::env::{split_paths, var_os};\nfn a() { let _ = var_os(\"X\"); }\n",
            vec!["lib.rs:1:", "lib.rs:2:"],
        ),
        (
            "use std::env::*;\nfn a() { let _ = vars(); }\n",
            vec!["lib.rs:1:", "lib.rs:2:"],
        ),
        (
            "use std::{env::{self, var}, path::Path};\nfn a() { let _ = var(\"X\"); }\n",
            vec!["lib.rs:1:", "lib.rs:2:"],
        ),
        (
            "use std::env as e;\nfn a() { let _ = e::var_os(\"X\"); }\n",
            vec!["lib.rs:2:"],
        ),
        (
            "use std::env::{self as e};\nfn a() { let _ = e::var_os(\"X\"); }\n",
            vec!["lib.rs:2:"],
        ),
        (
            "use std::{env::{self as e, split_paths}, path::Path};\nfn a() { e::vars(); }\n",
            vec!["lib.rs:2:"],
        ),
        // Only `split_paths` imported: a method or another module's `var` is not a read.
        (
            "use std::env::split_paths;\nfn a(m: &M) { let _ = m.var(\"X\"); let _ = cfg::var(1); }\n",
            vec![],
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lib.rs"), text).unwrap();
        let found = sites(dir.path());
        assert_eq!(found.len(), want.len(), "{text}\n{found:?}");
        for (f, w) in found.iter().zip(&want) {
            assert!(f.starts_with(w), "{text}\n{found:?}");
        }
    }
}

/// A brace inside a string or a char in a `#[cfg(test)]` module doesn't hide the production
/// code after the module.
#[test]
fn a_brace_in_a_test_string_does_not_hide_production_code() {
    for test_mod in [
        "#[cfg(test)]\nmod t {\n    fn x() { let _ = \"{\"; }\n}\n",
        "#[cfg(test)]\nmod t {\n    fn x() { let _ = \"\\\"{\"; }\n}\n",
        "#[cfg(test)]\nmod t {\n    fn x() { let _ = '{'; }\n}\n",
        "#[cfg(test)]\nmod t {\n    fn x<'a>(s: &'a str) { let _ = r#\"{\"#; }\n}\n",
        "#[cfg(test)]\nmod t {\n    /* { */\n    fn x() {}\n}\n",
        "#[cfg(test)]\nmod t {\n    /* outer /* { */ still a comment { */\n    fn x() {}\n}\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lib.rs"),
            format!("{test_mod}fn prod() {{ let _ = std::env::var(\"P\"); }}\n"),
        )
        .unwrap();
        let found = sites(dir.path());
        assert_eq!(found.len(), 1, "{test_mod}\n{found:?}");
        assert!(found[0].contains("prod"), "{found:?}");
    }
}
