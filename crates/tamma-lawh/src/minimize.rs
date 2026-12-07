//! Data minimisation for the hosted mirror: what leaves this computer for Tamma's cloud is
//! only what a decision needs. Every outgoing page file, decision wording, answer note and
//! comment passes [`Minimizer`] before the secret scanner:
//!
//! * home folders become `~` (`tamma_core::homes`, with known tokens redacted first);
//! * values of this process's environment variables become `[env]`;
//! * context-store content never leaves: files that are context-store data (`.seg`, `.zst`,
//!   `index.sqlite`, or under the context folder) are dropped, blocks marked
//!   `<!-- tamma:context -->` … `<!-- /tamma:context -->` are removed, and any path into the
//!   context folder is replaced;
//! * logs and test output (`.log` / `.txt` files and `<pre>` blocks of a page) are cut to a
//!   bounded excerpt: the first and last [`LOG_KEEP_LINES`] lines, at most [`LOG_KEEP_BYTES`].
//!
//! Binary files (images, fonts) are sent as they are; the scanner still reads them.

use std::path::{Path, PathBuf};

use tamma_core::homes::scrub_with_homes;

/// Lines kept at each end of a trimmed log excerpt.
pub const LOG_KEEP_LINES: usize = 40;
/// Bytes kept at each end of a trimmed log excerpt (long single lines).
pub const LOG_KEEP_BYTES: usize = 4096;
/// Environment values shorter than this are too common to replace (`1`, `en_US.UTF-8`, `zsh`).
const ENV_MIN_LEN: usize = 12;
/// Replaces a removed context-store block or line.
pub const CONTEXT_REMOVED: &str = "[context-store content removed]";
/// Replaces an environment variable value.
pub const ENV_REMOVED: &str = "[env]";

const CONTEXT_OPEN: &str = "<!-- tamma:context -->";
const CONTEXT_CLOSE: &str = "<!-- /tamma:context -->";

/// What is stripped from hosted uploads. `Default` strips nothing (tests and pre-sign-in);
/// [`Minimizer::local`] reads this computer's homes and environment.
#[derive(Debug, Clone, Default)]
pub struct Minimizer {
    homes: Vec<String>,
    env_values: Vec<String>,
    context_root: Option<PathBuf>,
}

impl Minimizer {
    /// An explicit minimiser (tests pass their own homes, values and context folder).
    pub fn new(homes: Vec<String>, env_values: Vec<String>, context_root: Option<PathBuf>) -> Self {
        let mut env_values: Vec<String> = env_values
            .into_iter()
            .map(|v| v.trim().to_owned())
            .filter(|v| v.chars().count() >= ENV_MIN_LEN)
            .collect();
        // Longest first, so a value that contains another is replaced whole.
        env_values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        env_values.dedup();
        Minimizer {
            homes,
            env_values,
            context_root,
        }
    }

    /// This computer: its home folders, its environment values and the context folder.
    pub fn local(context_root: Option<PathBuf>) -> Self {
        let env: Vec<String> = std::env::vars_os()
            .filter_map(|(_, v)| v.into_string().ok())
            .collect();
        Minimizer::new(tamma_core::homes::local_homes(), env, context_root)
    }

    /// True for a page file that is context-store data and is never uploaded.
    pub fn drops_file(&self, path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        let name = lower.rsplit('/').next().unwrap_or(&lower);
        if lower.ends_with(".seg") || lower.ends_with(".zst") || name == "index.sqlite" {
            return true;
        }
        // A page folder named like the context folder (`context/…`) holds copied store data.
        self.context_root
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            .is_some_and(|dir| lower.split('/').next() == Some(dir.to_ascii_lowercase().as_str()))
    }

    /// Minimised person-written text (decision wording, notes, comments).
    pub fn text(&self, text: &str) -> String {
        let out = strip_context_blocks(text);
        let out = self.strip_context_paths(&out);
        let homes: Vec<&str> = self.homes.iter().map(String::as_str).collect();
        let mut out = scrub_with_homes(&out, &homes);
        for v in &self.env_values {
            if out.contains(v.as_str()) {
                out = out.replace(v.as_str(), ENV_REMOVED);
            }
        }
        out
    }

    /// A minimised page file, or `None` when the file must not be uploaded at all. Text files
    /// are minimised; logs and `<pre>` blocks are trimmed; other bytes pass unchanged.
    pub fn file(&self, path: &str, bytes: &[u8]) -> Option<Vec<u8>> {
        if self.drops_file(path) {
            return None;
        }
        let lower = path.to_ascii_lowercase();
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Some(bytes.to_vec());
        };
        if !is_text_path(&lower) {
            return Some(bytes.to_vec());
        }
        let text = self.text(text);
        let text = if lower.ends_with(".log") || lower.ends_with(".txt") {
            trim_log(&text)
        } else if lower.ends_with(".html") || lower.ends_with(".htm") {
            trim_pre_blocks(&text)
        } else {
            text
        };
        Some(text.into_bytes())
    }

    /// Replaces every path into the context folder (up to the next space, quote or tag
    /// bracket) with [`CONTEXT_REMOVED`].
    fn strip_context_paths(&self, text: &str) -> String {
        let Some(root) = self.context_root.as_deref().and_then(Path::to_str) else {
            return text.to_owned();
        };
        let root = root.trim_end_matches(['/', '\\']);
        if root.len() < 2 || !text.contains(root) {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find(root) {
            out.push_str(&rest[..at]);
            out.push_str(CONTEXT_REMOVED);
            let after = &rest[at + root.len()..];
            let end = after
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`' | ')' | ']')
                })
                .unwrap_or(after.len());
            rest = &after[end..];
        }
        out.push_str(rest);
        out
    }
}

fn is_text_path(lower: &str) -> bool {
    [
        ".html", ".htm", ".css", ".js", ".mjs", ".json", ".md", ".txt", ".log", ".svg", ".csv",
        ".xml",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

/// Removes every `<!-- tamma:context -->` … `<!-- /tamma:context -->` block (an unclosed
/// block runs to the end of the text).
pub fn strip_context_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(CONTEXT_OPEN) {
        out.push_str(&rest[..start]);
        out.push_str(CONTEXT_REMOVED);
        let after = &rest[start + CONTEXT_OPEN.len()..];
        match after.find(CONTEXT_CLOSE) {
            Some(end) => rest = &after[end + CONTEXT_CLOSE.len()..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// A bounded excerpt of a log: the first and last [`LOG_KEEP_LINES`] lines (each end at most
/// [`LOG_KEEP_BYTES`]) with a marker of what was cut. Short logs are returned unchanged.
pub fn trim_log(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    if lines.len() <= LOG_KEEP_LINES * 2 && text.len() <= LOG_KEEP_BYTES * 2 {
        return text.to_owned();
    }
    let (head, tail) = if lines.len() > LOG_KEEP_LINES * 2 {
        (
            lines[..LOG_KEEP_LINES].concat(),
            lines[lines.len() - LOG_KEEP_LINES..].concat(),
        )
    } else {
        (text.to_owned(), text.to_owned())
    };
    let head = cut_bytes_from_start(&head, LOG_KEEP_BYTES);
    let tail = cut_bytes_from_end(&tail, LOG_KEEP_BYTES);
    let kept = head.len() + tail.len();
    let cut_lines = lines
        .len()
        .saturating_sub(head.matches('\n').count() + tail.matches('\n').count());
    let cut_bytes = text.len().saturating_sub(kept);
    let nl = if head.ends_with('\n') { "" } else { "\n" };
    format!("{head}{nl}… {cut_lines} lines ({cut_bytes} bytes) trimmed …\n{tail}")
}

fn cut_bytes_from_start(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn cut_bytes_from_end(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// Trims the body of every `<pre …>` block of an HTML page with [`trim_log`].
pub fn trim_pre_blocks(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    while let Some(rel) = lower[at..].find("<pre") {
        let open = at + rel;
        let next = lower.as_bytes().get(open + 4).copied();
        if !matches!(next, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r')) {
            out.push_str(&html[at..open + 4]);
            at = open + 4;
            continue;
        }
        let Some(gt) = lower[open..].find('>') else {
            break;
        };
        let body_start = open + gt + 1;
        let Some(close_rel) = lower[body_start..].find("</pre>") else {
            break;
        };
        let body_end = body_start + close_rel;
        out.push_str(&html[at..body_start]);
        out.push_str(&trim_log(&html[body_start..body_end]));
        at = body_end;
    }
    out.push_str(&html[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_logs_and_pre_blocks_stay_whole() {
        assert_eq!(trim_log("a\nb\n"), "a\nb\n");
        let html = "<pre class=x>one\ntwo</pre><p>x</p>";
        assert_eq!(trim_pre_blocks(html), html);
    }

    #[test]
    fn an_unclosed_context_block_runs_to_the_end() {
        assert_eq!(
            strip_context_blocks("a <!-- tamma:context --> secret"),
            format!("a {CONTEXT_REMOVED}")
        );
    }

    #[test]
    fn context_store_files_are_never_uploaded() {
        let m = Minimizer::new(vec![], vec![], Some(PathBuf::from("/state/context")));
        for path in [
            "segments/0001.seg",
            "turns/a.ZST",
            "store/index.sqlite",
            "context/turn.md",
        ] {
            assert!(m.drops_file(path), "{path}");
            assert_eq!(m.file(path, b"x"), None);
        }
        for path in ["index.html", "contextual.md", "assets/logo.png"] {
            assert!(!m.drops_file(path), "{path}");
        }
    }

    #[test]
    fn binary_files_pass_unchanged() {
        let m = Minimizer::new(vec!["/home/someone".into()], vec![], None);
        let png = [0x89, b'P', b'N', b'G', 0xff, 0xfe];
        assert_eq!(m.file("logo.png", &png).as_deref(), Some(&png[..]));
    }

    #[test]
    fn a_preformatted_lookalike_tag_is_not_a_pre_block() {
        let html = "<prefix>x</prefix>";
        assert_eq!(trim_pre_blocks(html), html);
    }
}
