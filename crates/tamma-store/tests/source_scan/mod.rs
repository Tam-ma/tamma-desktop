//! Shared helpers for the tests that read the repository's own production sources.

use std::path::{Path, PathBuf};

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// The source roots every scan covers: the workspace crates and the desktop's Rust side.
pub const ROOTS: &[&str] = &["crates", "apps/desktop/src-tauri/src"];

/// Production sources under `dir`: every `.sql` file and every Rust file that is not a test.
pub fn production_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if matches!(
                name.as_str(),
                "tests" | "target" | "node_modules" | ".git" | "benches" | "examples"
            ) {
                continue;
            }
            production_sources(&path, out);
        } else if name.ends_with(".sql") || (name.ends_with(".rs") && !is_test_file(&name)) {
            out.push(path);
        }
    }
}

fn is_test_file(name: &str) -> bool {
    name.ends_with("tests.rs")
        || name.ends_with("_test.rs")
        || name == "test_support.rs"
        || name == "testing.rs"
}

/// Whether an attribute gates the next item on tests (`#[cfg(test)]`, `#[cfg(all(test, unix))]`).
fn is_test_gate(attr: &str) -> bool {
    attr.starts_with("#[cfg(")
        && !attr.contains("not(")
        && (attr.starts_with("#[cfg(test)]")
            || attr.starts_with("#[cfg(all(test")
            || attr.contains("(test,") && !attr.contains("any("))
}

/// The file's lines with every test-gated item removed (a `mod x;` line, or a whole block).
/// Removed lines become empty, so line numbers still match the file.
pub fn production_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut lexer = Lexer::default();
    let mut skip_item = false;
    let mut depth: i64 = 0;
    let mut skipping_block = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if skipping_block {
            depth += lexer.braces(line);
            out.push(String::new());
            if depth <= 0 {
                skipping_block = false;
            }
            continue;
        }
        if lexer.is_code() && is_test_gate(trimmed) {
            skip_item = true;
            out.push(String::new());
            continue;
        }
        if skip_item {
            out.push(String::new());
            if trimmed.starts_with("#[") || trimmed.is_empty() {
                continue;
            }
            skip_item = false;
            depth = lexer.braces(line);
            skipping_block = depth > 0 || !trimmed.ends_with(';') && !trimmed.ends_with('}');
            continue;
        }
        lexer.braces(line);
        out.push(line.to_owned());
    }
    out
}

/// Counts braces in Rust source line by line, carrying string state across lines so braces
/// inside multi-line strings, raw strings, char literals and comments don't count.
#[derive(Debug, Default)]
pub struct Lexer {
    /// `None`: code. `Some(None)`: inside a normal string. `Some(Some(n))`: inside a raw string
    /// closed by `"` and `n` hashes.
    string: Option<Option<usize>>,
    block_comment: usize,
}

impl Lexer {
    pub fn is_code(&self) -> bool {
        self.string.is_none() && self.block_comment == 0
    }

    /// The net brace count of the next line.
    pub fn braces(&mut self, line: &str) -> i64 {
        self.scan(line).0
    }

    /// The next line with the contents of strings, char literals and comments blanked, so what
    /// is left is code.
    #[allow(dead_code)] // Used by act_sites, not by every test that shares this module.
    pub fn code(&mut self, line: &str) -> String {
        self.scan(line).1
    }

    fn scan(&mut self, line: &str) -> (i64, String) {
        let chars: Vec<char> = line.chars().collect();
        let mut code = vec![' '; chars.len()];
        let mut n = 0;
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let next = chars.get(i + 1).copied();
            if self.block_comment > 0 {
                if c == '*' && next == Some('/') {
                    self.block_comment -= 1;
                    i += 1;
                } else if c == '/' && next == Some('*') {
                    self.block_comment += 1;
                    i += 1;
                }
            } else if let Some(raw) = self.string {
                match raw {
                    None if c == '\\' => i += 1,
                    None if c == '"' => self.string = None,
                    Some(hashes)
                        if c == '"'
                            && chars[i + 1..]
                                .iter()
                                .take(hashes)
                                .filter(|h| **h == '#')
                                .count()
                                == hashes =>
                    {
                        self.string = None;
                        i += hashes;
                    }
                    _ => {}
                }
            } else {
                match c {
                    '/' if next == Some('/') => break,
                    '/' if next == Some('*') => {
                        self.block_comment += 1;
                        i += 1;
                    }
                    '"' => self.string = Some(None),
                    'r' if raw_prefix(&chars, i) && matches!(next, Some('"' | '#')) => {
                        let hashes = chars[i + 1..].iter().take_while(|h| **h == '#').count();
                        if chars.get(i + 1 + hashes) == Some(&'"') {
                            self.string = Some(Some(hashes));
                            i += 1 + hashes;
                        }
                    }
                    '\'' => {
                        // A char literal ('{', '\'', '\u{7b}'); a lifetime has no closing quote.
                        if next == Some('\\') {
                            if let Some(end) = chars
                                .get(i + 3..)
                                .and_then(|rest| rest.iter().position(|h| *h == '\''))
                            {
                                i += end + 3;
                            }
                        } else if chars.get(i + 2) == Some(&'\'') {
                            i += 2;
                        }
                    }
                    '{' => {
                        n += 1;
                        code[i] = c;
                    }
                    '}' => {
                        n -= 1;
                        code[i] = c;
                    }
                    _ => code[i] = c,
                }
            }
            i += 1;
        }
        (n, code.into_iter().collect())
    }
}

/// Whether the `r` at `i` starts a raw string literal (`r"`, `r#"`, `br"`), not an identifier.
fn raw_prefix(chars: &[char], i: usize) -> bool {
    let before = |k: usize| i.checked_sub(k).map(|p| chars[p]);
    !ident_char(before(1)) || before(1) == Some('b') && !ident_char(before(2))
}

fn ident_char(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}
