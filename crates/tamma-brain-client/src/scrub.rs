//! The last step before a typed request leaves for Tamma AI.
//!
//! A request is the person's own words, so it is sent (as the title, summary and labels), but two
//! things in it are never needed to plan the work and are not in the published policy:
//!
//! * **credentials** pasted by mistake (provider keys, forge tokens, JWTs, private keys) become
//!   `[REDACTED]`;
//! * **home folders** become `~`, so a pasted path keeps its project-relative part but never
//!   carries this computer's user name.
//!
//! Home folders are recognised in two ways, and where both match the longest match wins:
//! 1. the usual home locations of any user: macOS `/Users/<name>`, Linux `/home/<name>`, and
//!    Windows homes in any case and with `\`, `\\` or `/` separators: `C:\Users\<name>` (also
//!    `C%3A`), Git Bash `/c/Users/<name>`, WSL `/mnt/c/Users/<name>` and UNC shares
//!    (`\\server\c$\Users\<name>`, `\\?\UNC\...`), also inside `file:` addresses and after
//!    `\\?\` or `\\.\` prefixes. A Windows name runs to the next separator, a closing quote, a
//!    character Windows forbids in names, a line break or the end of the text (at most 255
//!    characters), so any case, script or punctuation is covered; ordinary words after a name
//!    that ends the path may go too, because privacy wins over exact wording;
//! 2. this computer's own home folder (`USERPROFILE` and `HOME`), matched exactly but ignoring
//!    case (Unicode-aware) and, for Windows, slash style and Git Bash or WSL spelling.
//!
//! A path is only rewritten where a path can start: at the start of the text, after a space, a
//! quote, a bracket, `=`, `:` (as in `host:/home/...`, but never a web address's `://`), `,`, `;`,
//! `*` or `|`, or right after a `file:` prefix or a Windows `\\?\` / `\\.\` prefix. Web
//! addresses (`https://host/users/me`), API routes (`GET /users/me`) and source files such as
//! `/home/hero.tsx` are left alone.
//!
//! [`split_request`] scrubs a whole request before cutting it into title and summary, so nothing
//! can slip through by straddling the cut. [`crate::protocol::IssueContext`] scrubs each field
//! again while serializing, so every caller (Desktop, CLI, chat, schedules) is covered.

use std::ops::Range;
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};

use crate::protocol::limits;

/// What a home folder is shortened to.
pub const HOME: &str = "~";

/// Longest Windows user name: a folder name holds at most 255 characters.
const MAX_NAME_CHARS: usize = 255;
/// Most path prefixes (`file:///`, `\\?\`, ...) looked through before a path; a longer chain is
/// treated as a path start, so the check fails toward scrubbing and never recurses.
const MAX_PREFIX_CHAIN: usize = 8;

/// Multi-letter extensions of source, web, config and asset files. A bare `/home/<x>.<ext>` with
/// one of these is a file such as `/home/hero.tsx`; any other bare `/home/<x>` (including
/// `john.doe`) is a home folder.
const FILE_EXTENSIONS: &[&str] = &[
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "svelte", "vue", "astro", "html", "htm", "css", "scss",
    "sass", "less", "rs", "py", "go", "rb", "java", "kt", "swift", "cc", "cpp", "cxx", "hpp", "cs",
    "php", "sh", "bash", "zsh", "sql", "graphql", "gql", "proto", "json", "jsonc", "yaml", "yml",
    "toml", "xml", "ini", "md", "mdx", "txt", "rst", "svg", "png", "jpg", "jpeg", "webp", "gif",
    "ico", "woff", "woff2", "pdf", "lock", "map",
];

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!()))
}

/// The root of a home folder, up to where the user name starts:
/// * `win`: Windows homes in any case and with `\`, `\\` (escaped) or `/` separators: the drive
///   form `C:\Users\` (also `C%3A` as in `file:///c%3A/...`), Git Bash `/c/Users/`, WSL
///   `/mnt/c/Users/`, and UNC shares `\\server\c$\Users\`, `\\server\Users\`, `//server/...`,
///   `\\?\UNC\server\...` and `\\.\UNC\server\...`; `sep` is the separator after `Users`;
/// * `mac`: macOS `/Users/`, keeping its capital so `/users/me` routes are left alone;
/// * `linux`: Linux `/home/`.
fn home_root() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let sep = r"(?:\\\\|\\|/)";
        let segment = r#"[^\\/\s"'<>|:*?]+"#;
        let unc = r"(?:\\\\\\\\[?.]\\\\UNC\\\\|\\\\[?.]\\UNC\\|//[?.]/UNC/|\\\\\\\\|\\\\|//)";
        compile(&format!(
            r"(?P<win>(?i:(?:[a-z](?::|%3a){sep}|(?:/mnt)?/[a-z]{sep}|{unc}{segment}{sep}(?:{segment}{sep})?)users(?P<sep>{sep})))|(?P<mac>/Users/)|(?P<linux>/home/)"
        ))
    })
}

/// Prefixes right after which a path starts: `file:` addresses with an empty or `localhost` host
/// (any case), and Windows extended-length (`\\?\C:\...`, as `canonicalize` returns them) and
/// device (`\\.\C:\...`) paths in plain, slash and escaped spelling. Longer prefixes come first.
const PATH_PREFIXES: &[&str] = &[
    "file://localhost/",
    "file://localhost",
    "file:///",
    "file://",
    r"\\\\?\\",
    r"\\\\.\\",
    r"\\?\",
    r"\\.\",
    "//?/",
    "//./",
];

/// Whether `text` ends with `suffix`, ignoring ASCII case.
fn ends_with_ascii_ci(text: &str, suffix: &str) -> bool {
    text.len() >= suffix.len()
        && text.is_char_boundary(text.len() - suffix.len())
        && text[text.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// Where a path may start at byte `at`: `None` inside a word or a web address (`https://...`);
/// otherwise the opening quote right before the path, if there is one. A path starts at the
/// start of the text, after a space, a quote, an opening bracket, a list/assignment mark or a `:`
/// (`host:/home/...`, `PATH=...:/home/...`), after `file:` before `//server/...`, or right after one of
/// [`PATH_PREFIXES`] that itself starts where a path can. The loop is bounded, never recursive.
fn path_context(text: &str, mut at: usize) -> Option<Option<char>> {
    for _ in 0..MAX_PREFIX_CHAIN {
        let before = &text[..at];
        let Some(c) = before.chars().next_back() else {
            return Some(None);
        };
        if let Some(prefix) = PATH_PREFIXES.iter().find(|p| ends_with_ascii_ci(before, p)) {
            at -= prefix.len();
            continue;
        }
        return match c {
            ':' if !text[at..].starts_with("//") => Some(None),
            ':' if ends_with_ascii_ci(before, "file:") => {
                at -= "file:".len();
                continue;
            }
            '"' | '\'' | '`' => Some(Some(c)),
            c if c.is_whitespace() || "([{<=,;*|".contains(c) => Some(None),
            _ => None,
        };
    }
    Some(None)
}

/// Whether a path may start at byte `at` (see [`path_context`]).
fn path_starts_at(text: &str, at: usize) -> bool {
    path_context(text, at).is_some()
}

/// Whether byte `at` ends a path segment: the end of the text, a separator, or any character
/// that cannot continue a file or user name.
fn segment_ends_at(text: &str, at: usize) -> bool {
    text[at..].chars().next().is_none_or(|c| {
        !(c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
            || c == '.' && {
                // `.../alice.` ends a sentence; `.../alice.bak` continues the name.
                text[at + 1..]
                    .chars()
                    .next()
                    .is_none_or(|n| !(n.is_alphanumeric() || n == '_'))
            }
    })
}

/// Byte length of a Unix user name at the start of `s`: one word (Unix names hold no
/// whitespace), with dots and apostrophes inside (`john.doe`, `o'brien`). It ends at whitespace,
/// a separator, a quote, a bracket or clause punctuation; a `.` ending it ends the sentence and
/// is kept.
fn unix_name_len(s: &str) -> usize {
    let mut end = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let apostrophe = matches!(c, '\'' | '\u{2019}')
            && end > 0
            && chars.peek().is_some_and(|&(_, n)| n.is_alphanumeric());
        let stops = c.is_whitespace()
            || c.is_control()
            || r#"\/"'`<>|:*?,;()[]{}!"#.contains(c)
            || c == '\u{2019}';
        if stops && !apostrophe {
            break;
        }
        end = i + c.len_utf8();
    }
    s[..end].trim_end_matches('.').len()
}

/// Byte length of a Windows user name at the start of `s`. A Windows name may hold almost any
/// character (spaces, dots, commas, apostrophes, brackets, any script), so it runs to the first
/// `\` or `/`, the closing `quote` when the path opened with one, a character Windows forbids in
/// names (`<>:"|?*`), a line break or the end of the text, up to [`MAX_NAME_CHARS`]. When no
/// separator or quote ends it, ordinary words after the name go too: privacy wins over exact
/// wording. Trailing dots and spaces (which Windows names never end with) are kept.
fn windows_name_len(s: &str, quote: Option<char>) -> usize {
    let mut end = 0;
    let mut chars = s.char_indices().peekable();
    for count in 0.. {
        let Some((i, c)) = chars.next() else { break };
        let closes = Some(c) == quote && !chars.peek().is_some_and(|&(_, n)| n.is_alphanumeric());
        if closes || matches!(c, '\\' | '/') {
            return i;
        }
        if count == MAX_NAME_CHARS
            || c.is_control()
            || matches!(c, '\u{2028}' | '\u{2029}')
            || r#"<>:"|?*"#.contains(c)
        {
            break;
        }
        end = i + c.len_utf8();
    }
    s[..end]
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .len()
}

/// Byte ranges of each user's home folder in its usual location (root and user name).
fn standard_spans(text: &str) -> Vec<Range<usize>> {
    let re = home_root();
    let mut spans = Vec::new();
    let mut from = 0;
    while let Some(caps) = re.captures_at(text, from) {
        let Some(root) = caps.get(0) else { break };
        let rest = &text[root.end()..];
        let name = match path_context(text, root.start()) {
            None => 0,
            Some(quote) if caps.name("win").is_some() => windows_name_len(rest, quote),
            Some(_) => {
                let len = unix_name_len(rest);
                let name = &rest[..len];
                let keep = if caps.name("mac").is_some() {
                    // `/Users/Shared` is not anyone's home folder.
                    name == "Shared"
                } else {
                    // A bare `/home/<x>.<ext>` with a known file extension is a file.
                    !rest[len..].starts_with('/')
                        && name.rsplit_once('.').is_some_and(|(_, ext)| {
                            FILE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
                        })
                };
                if keep {
                    0
                } else {
                    len
                }
            }
        };
        if name == 0 {
            // Roots start with an ASCII byte, so the next byte is a character boundary.
            from = root.start() + 1;
            continue;
        }
        spans.push(root.start()..root.end() + name);
        from = root.end() + name;
    }
    spans
}

/// This computer's home folders: `USERPROFILE` (Windows) and `HOME`, both when set.
fn local_homes() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in ["USERPROFILE", "HOME"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim().trim_end_matches(['/', '\\']).to_owned();
            if v.len() > 2 && v.contains(['/', '\\']) && !out.contains(&v) {
                out.push(v);
            }
        }
    }
    out
}

/// A pattern for `home` exactly, ignoring case (Unicode-aware, so an accented upper-case name matches its lower case).
/// Windows-style homes also match with `\`, `\\` or `/` separators, with `%3A` for the drive
/// colon, and in their Git Bash (`/c/...`) and WSL (`/mnt/c/...`) spellings.
fn home_pattern(home: &str) -> Option<Regex> {
    if home.is_empty() {
        return None;
    }
    let windows = home.contains('\\') || home.as_bytes().get(1) == Some(&b':');
    let pattern = if windows {
        let parts: Vec<&str> = home.split(['\\', '/']).collect();
        let sep = r"(?:\\\\|\\|/)";
        let first = match parts[0]
            .strip_suffix(':')
            .filter(|d| d.chars().count() == 1)
        {
            Some(drive) => {
                let drive = regex::escape(drive);
                format!("(?:{drive}(?::|%3a)|(?:/mnt)?/{drive})")
            }
            None => regex::escape(parts[0]),
        };
        let mut pattern = first;
        for part in &parts[1..] {
            pattern.push_str(sep);
            pattern.push_str(&regex::escape(part));
        }
        pattern
    } else {
        regex::escape(home)
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .build()
        .ok()
}

/// Byte ranges of whole-path occurrences of this computer's `home`.
fn local_spans(text: &str, home: &str) -> Vec<Range<usize>> {
    let Some(re) = home_pattern(home) else {
        return Vec::new();
    };
    let mut spans = Vec::new();
    let mut from = 0;
    while let Some(m) = re.find_at(text, from) {
        if path_starts_at(text, m.start()) && segment_ends_at(text, m.end()) {
            spans.push(m.range());
            from = m.end();
        } else {
            from = m.start() + text[m.start()..].chars().next().map_or(1, char::len_utf8);
        }
    }
    spans
}

/// Replaces each span with `~`. Overlapping spans (a usual-location match and this computer's
/// home starting at the same place, say) are merged, so the longest always wins.
fn replace_spans(text: &str, mut spans: Vec<Range<usize>>) -> String {
    spans.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut current: Option<Range<usize>> = None;
    for span in spans {
        match &mut current {
            Some(cur) if span.start < cur.end => cur.end = cur.end.max(span.end),
            _ => {
                if let Some(done) = current.replace(span) {
                    out.push_str(&text[last..done.start]);
                    out.push_str(HOME);
                    last = done.end;
                }
            }
        }
    }
    if let Some(done) = current {
        out.push_str(&text[last..done.start]);
        out.push_str(HOME);
        last = done.end;
    }
    out.push_str(&text[last..]);
    out
}

/// Scrubs one piece of request text against the given local home folders (tests pass their own).
pub fn scrub_with_homes(text: &str, homes: &[&str]) -> String {
    let out = tamma_core::redact::redact_known_tokens(text);
    let mut spans = standard_spans(&out);
    for home in homes {
        spans.extend(local_spans(&out, home));
    }
    replace_spans(&out, spans)
}

/// Scrubs one piece of request text for this computer.
pub fn scrub_request_text(text: &str) -> String {
    let homes = local_homes();
    let homes: Vec<&str> = homes.iter().map(String::as_str).collect();
    scrub_with_homes(text, &homes)
}

/// Scrubs, then keeps at most `max` characters (a replacement can be longer than what it hid).
pub fn scrub_clipped(text: &str, max: usize) -> String {
    let out = scrub_request_text(text);
    if out.chars().count() <= max {
        out
    } else {
        out.chars().take(max).collect()
    }
}

/// Scrubs a whole typed request, then cuts it into the title (first 256 characters) and the
/// summary (the rest), so nothing straddling the cut escapes the scrub.
pub fn split_request(request: &str) -> (String, String) {
    let clean = scrub_request_text(request);
    let mut chars = clean.chars();
    let title: String = chars.by_ref().take(limits::MAX_TITLE_CHARS).collect();
    (title, chars.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paths are assembled at runtime so the source never holds a real-looking home folder.
    fn users() -> String {
        ["", "Users", ""].join("/")
    }

    fn scrub(text: &str) -> String {
        scrub_with_homes(text, &[])
    }

    #[test]
    fn macos_and_linux_homes_lose_the_user_name() {
        let u = users();
        assert_eq!(
            scrub(&format!("Fix {u}alice/code/app/src/main.rs")),
            "Fix ~/code/app/src/main.rs"
        );
        assert_eq!(scrub(&format!("my home is {u}alice.")), "my home is ~.");
        assert_eq!(scrub(&format!("(\"{u}alice\")")), "(\"~\")");
        assert_eq!(
            scrub(&format!("open file://{u}alice/x.txt")),
            "open file://~/x.txt"
        );
        assert_eq!(scrub("log in /home/carol/w/x.py!"), "log in ~/w/x.py!");
        assert_eq!(scrub("cd /home/carol"), "cd ~");
        assert_eq!(scrub("(/home/carol)."), "(~).");
        assert_eq!(
            scrub("scp build:/home/carol/out.log ."),
            "scp build:~/out.log ."
        );
        assert_eq!(
            scrub("PATH=/usr/bin:/home/carol/bin"),
            "PATH=/usr/bin:~/bin"
        );
        assert_eq!(scrub(&format!("rsync host:{u}alice/x")), "rsync host:~/x");
        assert_eq!(scrub(&format!("HOME={u}john.doe/a")), "HOME=~/a");
        assert_eq!(scrub(&format!("{u}Shared/x")), format!("{u}Shared/x"));
    }

    #[test]
    fn every_windows_spelling_loses_the_user_name() {
        let cases = [
            (
                ["C:", "Users", "John Doe", "proj", "a.rs"].join("\\"),
                "~\\proj\\a.rs".to_owned(),
            ),
            (
                ["c:", "users", "alice", "proj"].join("/"),
                "~/proj".to_owned(),
            ),
            (
                ["C:", "Users", "alice", "proj"].join("\\\\"),
                "~\\\\proj".to_owned(),
            ),
            (
                ["D:", "USERS", "Mary Ann Lee", "x"].join("\\"),
                "~\\x".to_owned(),
            ),
            (format!("/c{}alice/proj", users()), "~/proj".to_owned()),
            (format!("/mnt/c{}alice/proj", users()), "~/proj".to_owned()),
            (
                ["", "c", "users", "alice", "proj"].join("/"),
                "~/proj".to_owned(),
            ),
            (
                ["", "mnt", "c", "users", "alice", "proj"].join("/"),
                "~/proj".to_owned(),
            ),
            (
                ["", "c", "Users", "John Doe", "proj"].join("/"),
                "~/proj".to_owned(),
            ),
            (
                format!(
                    r"\\?\{}",
                    ["C:", "Users", "alice", "proj", "main.rs"].join("\\")
                ),
                r"\\?\~\proj\main.rs".to_owned(),
            ),
            (
                format!("//?/{}", ["C:", "Users", "alice", "x"].join("/")),
                "//?/~/x".to_owned(),
            ),
            (
                format!("file:///{}", ["c:", "users", "alice", "x"].join("/")),
                "file:///~/x".to_owned(),
            ),
            (
                format!("file:///{}", ["C:", "Users", "John Doe", "x"].join("/")),
                "file:///~/x".to_owned(),
            ),
            (
                [&["C:", "Users", "alice"].join("\\"), " and foo/bar"].concat(),
                // Over-redaction is preferred to leaking part of a name.
                "~/bar".to_owned(),
            ),
        ];
        for (path, want) in cases {
            let out = scrub(&format!("see {path} now"));
            assert_eq!(out, format!("see {want} now"), "{path}");
        }
        let quoted = format!("`{}`", ["C:", "Users", "John Doe"].join("\\"));
        assert_eq!(scrub(&quoted), "`~`");
        let end = ["C:", "Users", "John Doe"].join("\\");
        assert_eq!(scrub(&format!("home: {end}")), "home: ~");
    }

    /// Windows names of any case, script or shape, followed by a separator: the whole name goes.
    #[test]
    fn any_windows_name_before_a_separator_is_removed_whole() {
        for name in names() {
            for root in [
                ["C:", "Users", &name, "proj"].join("\\"),
                ["C:", "Users", &name, "proj"].join("\\\\"),
                ["c:", "users", &name, "proj"].join("/"),
                ["", "c", "users", &name, "proj"].join("/"),
                ["", "mnt", "c", "users", &name, "proj"].join("/"),
                format!("file:///{}", ["C:", "Users", &name, "proj"].join("/")),
                format!(r"\\?\{}", ["C:", "Users", &name, "proj"].join("\\")),
            ] {
                let out = scrub(&format!("see {root} now"));
                assert!(
                    out.starts_with("see ") && out.contains('~') && out.ends_with("proj now"),
                    "{name}: {out}"
                );
                for part in name.split([' ', '.', '\'']).filter(|p| p.len() > 1) {
                    assert!(!out.contains(part), "{name}: {out}");
                }
            }
        }
    }

    /// A Windows name that ends the path: up to four words go, whatever follows.
    #[test]
    fn a_windows_name_ending_the_path_is_removed() {
        for name in names() {
            for after in [".", ",", ":", "!", "?", ")", ">", "}", "\n", "\r\n", ""] {
                let text = format!("home {}{after}rest", ["C:", "Users", &name].join("\\"));
                let out = scrub(&text);
                for part in name.split([' ', '.', '\'']).filter(|p| p.len() > 1) {
                    assert!(!out.contains(part), "{name}{after}: {out}");
                }
            }
        }
        let denied = format!(
            "cannot open {}: Permission denied",
            ["C:", "Users", "John Doe"].join("\\")
        );
        assert_eq!(scrub(&denied), "cannot open ~: Permission denied");
        assert_eq!(
            scrub(&format!("{}.", ["C:", "Users", "John Doe"].join("\\"))),
            "~."
        );
        assert_eq!(
            scrub(&format!("{}\nnext", ["C:", "Users", "John Doe"].join("\\"))),
            "~\nnext"
        );
    }

    /// User names that broke earlier shape rules: lower case, particles, initials, apostrophes,
    /// four words, Arabic and Japanese.
    fn names() -> Vec<String> {
        vec![
            "john doe".into(),
            "Mary van der Berg".into(),
            "Dr. Smith".into(),
            "John A. Doe".into(),
            "Maria De La Cruz".into(),
            "O'Brien".into(),
            "Pat O'Brien".into(),
            "\u{645}\u{62d}\u{645}\u{62f} \u{62f}\u{631}\u{648}\u{64a}\u{634}".into(),
            "\u{5c71}\u{7530} \u{592a}\u{90ce}".into(),
        ]
    }

    #[test]
    fn unix_names_with_apostrophes_and_file_addresses_in_any_case() {
        let u = users();
        assert_eq!(scrub(&format!("{u}O'Brien/proj")), "~/proj");
        assert_eq!(scrub("/home/o'brien/proj"), "~/proj");
        assert_eq!(scrub(&format!("'{u}alice'")), "'~'");
        for prefix in ["File://", "FILE://", "file://localhost", "FILE://LOCALHOST"] {
            let out = scrub(&format!("{prefix}{u}alice/x"));
            assert!(
                out.ends_with("~/x") && !out.contains("alice"),
                "{prefix}: {out}"
            );
        }
        assert_eq!(
            scrub(&format!(
                "FILE:///{}",
                ["c:", "users", "alice", "x"].join("/")
            )),
            "FILE:///~/x"
        );
    }

    /// A long chain of path prefixes is looked through without recursion, on a small stack.
    #[test]
    fn a_long_prefix_chain_cannot_overflow_the_stack() {
        let text = format!("{}{}alice", "//?/".repeat(8_000), users());
        // Compile the patterns on this thread, so the small stack only runs the scan.
        let _ = scrub("warm up");
        let out = std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || scrub(&text))
            .unwrap()
            .join()
            .unwrap();
        assert!(out.ends_with('~') && !out.contains("alice"));
    }

    #[test]
    fn the_local_home_is_shortened_exactly() {
        let mac = format!("{}dana", users());
        assert!(local_spans(&format!("{mac}bot/b.rs"), &mac).is_empty());
        assert_eq!(
            scrub_with_homes(&format!("see {mac}/proj/a.rs, not {mac}bot/b.rs"), &[&mac]),
            // The exact local home stops at `dana`; `danabot` is another user's home folder.
            "see ~/proj/a.rs, not ~/b.rs"
        );
        let odd = "/srv/people/dana";
        assert_eq!(scrub_with_homes("at /srv/people/dana.", &[odd]), "at ~.");
        assert_eq!(
            scrub_with_homes("https://example.test/srv/people/dana/x", &[odd]),
            "https://example.test/srv/people/dana/x"
        );
        // Git Bash and WSL spellings of this computer's Windows home, whatever their case.
        let lower = ["C:", "Users", "dana q"].join("\\");
        for pasted in [
            ["", "c", "Users", "dana q", "repo"].join("/"),
            ["", "mnt", "c", "users", "dana q", "repo"].join("/"),
        ] {
            assert_eq!(
                scrub_with_homes(&format!("in {pasted}"), &[&lower]),
                "in ~/repo"
            );
        }
        assert_eq!(scrub_with_homes("plain text", &[""]), "plain text");
        // Unicode case folding (accented capitals match their lower case), and a custom root.
        let jose = ["C:", "Users", "JOS\u{c9} GARC\u{cd}A"].join("\\");
        let pasted = ["c:", "users", "jos\u{e9} garc\u{ed}a", "proj"].join("\\");
        assert_eq!(
            scrub_with_homes(&format!("in {pasted}"), &[&jose]),
            "in ~\\proj"
        );
        let uber = ["D:", "Work", "\u{dc}ber"].join("\\");
        let pasted = ["d:", "work", "\u{fc}ber", "proj"].join("\\");
        assert_eq!(
            scrub_with_homes(&format!("in {pasted}"), &[&uber]),
            "in ~\\proj"
        );
        let pasted = ["/d", "work", "\u{fc}ber", "proj"].join("/");
        assert_eq!(
            scrub_with_homes(&format!("in {pasted}"), &[&uber]),
            "in ~/proj"
        );
        let john = ["C:", "Users", "john doe"].join("\\");
        let pasted = format!("FILE:///{}", ["c:", "users", "john doe", "proj"].join("/"));
        assert_eq!(scrub_with_homes(&pasted, &[&john]), "FILE:///~/proj");
        let win = ["C:", "Users", "Dana Q"].join("\\");
        let pasted = ["c:", "users", "dana q", "repo"].join("/");
        assert_eq!(
            scrub_with_homes(&format!("in {pasted}"), &[&win]),
            "in ~/repo"
        );
    }

    #[test]
    fn unc_device_and_encoded_windows_paths_lose_the_user_name() {
        let cases = [
            format!(r"\\{}", ["s1", "c$", "Users", "alice", "proj"].join("\\")),
            format!(r"\\{}", ["s1", "Users", "alice", "proj"].join("\\")),
            format!(
                r"\\\\{}",
                ["s1", "c$", "Users", "alice", "proj"].join(r"\\")
            ),
            format!("//{}", ["s1", "c$", "Users", "alice", "proj"].join("/")),
            format!(
                r"\\?\UNC\{}",
                ["s1", "c$", "Users", "alice", "proj"].join("\\")
            ),
            format!(
                r"\\.\UNC\{}",
                ["s1", "c$", "Users", "alice", "proj"].join("\\")
            ),
            format!(
                "file://{}",
                ["s1", "c$", "Users", "alice", "proj"].join("/")
            ),
            format!(r"\\.\{}", ["C:", "Users", "alice", "proj"].join("\\")),
            format!("//./{}", ["C:", "Users", "alice", "proj"].join("/")),
            format!("file:///{}", ["c%3A", "Users", "alice", "proj"].join("/")),
            format!("file:///{}", ["C%3a", "users", "alice", "proj"].join("/")),
        ];
        for path in cases {
            let out = scrub(&format!("see {path} now"));
            assert!(
                !out.contains("alice") && out.ends_with("proj now"),
                "{path}: {out}"
            );
        }
    }

    #[test]
    fn dotted_home_folders_are_home_folders_unless_they_name_a_source_file() {
        for kept in [
            "/home/hero.tsx",
            "/home/main.rs",
            "/home/notes.MD",
            "/home/site.woff2",
        ] {
            assert_eq!(scrub(&format!("see {kept}")), format!("see {kept}"));
        }
        for name in ["john.doe", "a.b", "dana.x", "j.smith.jr", "x.y.z"] {
            assert_eq!(scrub(&format!("see /home/{name}")), "see ~", "{name}");
            assert_eq!(scrub(&format!("see /home/{name}.")), "see ~.", "{name}");
        }
    }

    #[test]
    fn a_windows_name_runs_to_the_closing_quote_or_line_break() {
        let long = "Mary Ann van der Berg (Work), Jr";
        for (q, tail) in [('"', " and more"), ('\'', " and more"), ('`', ".")] {
            let text = format!("{q}{}{q}{tail}", ["C:", "Users", long].join("\\"));
            assert_eq!(scrub(&text), format!("{q}~{q}{tail}"));
        }
        let text = format!("{}\u{2028}next", ["C:", "Users", long].join("\\"));
        assert_eq!(scrub(&text), "~\u{2028}next");
        let name = "q".repeat(255);
        let text = format!("{} end", ["C:", "Users", &name, "x"].join("\\"));
        assert_eq!(scrub(&text), "~\\x end");
    }

    #[test]
    fn the_longest_home_wins_where_matches_overlap() {
        let home = ["C:", "Users", "John Q. Public, Jr"].join("\\");
        let text = format!("{}. Done", home);
        assert_eq!(scrub_with_homes(&text, &[&home]), "~");
        assert_eq!(
            replace_spans("abcdefgh", vec![2..4, 2..6, 5..7, 0..1]),
            "~b~h"
        );
    }

    /// A small deterministic generator (xorshift64), so every run checks the same cases.
    struct Gen(u64);

    impl Gen {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        fn latin(&mut self, min: usize, max: usize) -> String {
            let len = min + self.below(max - min + 1);
            (0..len)
                .map(|_| NAME_LETTERS[self.below(NAME_LETTERS.len())])
                .collect()
        }

        fn chars_in(&mut self, start: u32, span: u32, min: usize, max: usize) -> String {
            let len = min + self.below(max - min + 1);
            (0..len)
                .filter_map(|_| char::from_u32(start + self.below(span as usize) as u32))
                .collect()
        }

        /// A Windows user name: 1 to 8 words of mixed case, accents, Arabic, CJK, initials,
        /// apostrophes, hyphens, brackets and commas, at most 255 characters.
        fn windows_name(&mut self) -> String {
            let words = 1 + self.below(8);
            let mut parts = Vec::new();
            for _ in 0..words {
                parts.push(match self.below(9) {
                    0 | 1 => self.latin(2, 10),
                    2 => self.chars_in(0x628, 0x23, 2, 6),
                    3 => self.chars_in(0x4e00, 0x500, 1, 4),
                    4 => format!("{}.", self.latin(1, 1)),
                    5 => format!("{}'{}", self.latin(1, 3), self.latin(2, 8)),
                    6 => format!("{}-{}", self.latin(2, 6), self.latin(2, 6)),
                    7 => format!("({})", self.latin(2, 8)),
                    _ if self.below(4) == 0 => self.latin(40, 90),
                    _ => format!("{},", self.latin(2, 8)),
                });
            }
            let name: String = parts.join(" ").chars().take(MAX_NAME_CHARS).collect();
            // Windows names never end with a space or a dot.
            let name = name.trim_end_matches([' ', '.']).to_owned();
            if name.is_empty() {
                "Qz".into()
            } else {
                name
            }
        }

        /// A Unix user name: letters with dots, dashes, underscores or apostrophes inside.
        fn unix_name(&mut self) -> String {
            let mut name = self.latin(1, 6).to_lowercase();
            for _ in 0..self.below(3) {
                let joint = [".", "-", "_", "'"][self.below(4)];
                name.push_str(joint);
                name.push_str(&self.latin(1, 6).to_lowercase());
            }
            let ext = name.rsplit_once('.').map(|(_, e)| e.to_owned());
            if ext.is_some_and(|e| FILE_EXTENSIONS.contains(&e.as_str())) {
                name.push('q');
            }
            name
        }
    }

    /// Letters for generated names. None of them occurs in the path templates below (`Users`,
    /// `mnt`, `UNC`, `file`, `localhost`, `home`, `Data`, `s1`, `c$`, digits), so a name token in
    /// the output is a leak, never a coincidence.
    const NAME_LETTERS: &[char] = &[
        'b', 'g', 'j', 'k', 'p', 'q', 'v', 'w', 'x', 'y', 'z', 'B', 'G', 'J', 'K', 'P', 'Q', 'V',
        'W', 'X', 'Y', 'Z', '\u{e9}', '\u{c9}', '\u{fc}', '\u{dc}', '\u{f1}', '\u{d1}', '\u{f8}',
        '\u{e7}',
    ];

    /// Every way a path can end in the generated cases.
    const ENDINGS: &[&str] = &[
        ".", ",", ";", ":", "!", "?", ")", "}", ">", "\n", "\r\n", "\u{2028}", "\u{2029}",
    ];

    /// Name tokens of two or more characters, which must never reach the output.
    fn tokens(name: &str) -> Vec<&str> {
        name.split(|c: char| !c.is_alphanumeric())
            .filter(|t| t.chars().count() >= 2)
            .collect()
    }

    /// Every Windows home root, by separator.
    fn windows_roots() -> Vec<(String, &'static str)> {
        let mut roots = Vec::new();
        for sep in ["\\", "\\\\", "/"] {
            let lead = sep.repeat(2);
            for root in [
                ["C:", "Users", ""].join(sep),
                ["c:", "users", ""].join(sep),
                format!("{lead}{}", ["s1", "c$", "Users", ""].join(sep)),
                format!("{lead}{}", ["s1", "Users", ""].join(sep)),
            ] {
                roots.push((root, sep));
            }
        }
        for root in [
            r"\\?\C:\Users\",
            r"\\.\C:\Users\",
            r"\\?\UNC\s1\c$\Users\",
            r"\\.\UNC\s1\c$\Users\",
        ] {
            roots.push((root.to_owned(), "\\"));
        }
        roots.push((r"\\\\?\\C:\\Users\\".to_owned(), "\\\\"));
        for root in [
            "//?/C:/Users/",
            "/c/Users/",
            "/mnt/c/users/",
            "file:///C:/Users/",
            "FILE:///c%3A/Users/",
            "file://localhost/C:/Users/",
            "file://s1/c$/Users/",
        ] {
            roots.push((root.to_owned(), "/"));
        }
        roots
    }

    /// One line per way of writing `root` + `name`: continuing, ending before each mark, and
    /// quoted. Lines never affect each other, so they are checked together.
    fn lines(root: &str, name: &str, sep: &str) -> String {
        let mut out = vec![format!("1 {root}{name}{sep}1234")];
        for end in ENDINGS {
            out.push(format!("1 {root}{name}{end} 9"));
        }
        for q in ['"', '\'', '`'] {
            out.push(format!("1 {q}{root}{name}{q} 9"));
            out.push(format!("1 {q}{root}{name}{sep}1234{q} 9"));
        }
        out.join("\n")
    }

    fn assert_no_tokens(name: &str, text: &str, out: &str) {
        for token in tokens(name) {
            assert!(
                !out.contains(token),
                "{token:?} of {name:?} leaked\nin:  {text:?}\nout: {out:?}"
            );
        }
    }

    /// Generated names in every path form: no name token of two or more characters survives.
    #[test]
    fn generated_names_never_survive_in_any_path_form() {
        let mut generator = Gen(0x5eed_1234_abcd_0042);
        let roots = windows_roots();
        for _ in 0..150 {
            let name = generator.windows_name();
            for (root, sep) in &roots {
                let text = lines(root, &name, sep);
                assert_no_tokens(&name, &text, &scrub(&text));
                // The name as the very end of the text.
                let text = format!("1 {root}{name}");
                assert_no_tokens(&name, &text, &scrub(&text));
            }
            let unix = generator.unix_name();
            for root in ["/Users/", "/home/"] {
                for before in ["1 ", "1 file://", "1 host:", "1 (", "1 \"", "1 PATH=/bin:"] {
                    let text = lines(&format!("{before}{root}"), &unix, "/");
                    assert_no_tokens(&unix, &text, &scrub(&text));
                }
                let text = format!("1 {root}{unix}");
                assert_no_tokens(&unix, &text, &scrub(&text));
            }
        }
    }

    /// The same generated names as this computer's own home, in a usual location and in a custom
    /// one, written in every spelling and case.
    #[test]
    fn generated_local_homes_never_survive() {
        let mut generator = Gen(0x0bad_cafe_f00d_0007);
        for _ in 0..150 {
            let name = generator.windows_name();
            for home in [
                ["C:", "Users", &name].join("\\"),
                ["D:", "Data", &name].join("\\"),
            ] {
                let lower = home.to_lowercase();
                let upper = home.to_uppercase();
                let slashed = lower.replace('\\', "/");
                let drive = home[..1].to_lowercase();
                let rest = home[3..].replace('\\', "/");
                for spelling in [
                    home.clone(),
                    lower.clone(),
                    upper,
                    slashed,
                    home.replace('\\', "\\\\"),
                    format!("/{drive}/{rest}"),
                    format!("/mnt/{drive}/{rest}"),
                    format!("file:///{}", home.replace('\\', "/")),
                ] {
                    let text = lines("", &spelling, "/");
                    let out = scrub_with_homes(&text, &[&home]);
                    assert_no_tokens(&name, &text, &out);
                }
            }
        }
    }

    #[test]
    fn ordinary_text_routes_and_urls_are_untouched() {
        for text in [
            "GET /users/me",
            "GET /users/123/orders and /home/hero.tsx",
            "see https://example.test/Users/guide and https://example.test/home/alice/x",
            "see s3://home/carol/x and https://home/carol",
            "Add users/home pages; the token refresh flow; sk-adapter-cloudflare.",
            "Use a/Users/b and C:Users",
        ] {
            assert_eq!(scrub(text), text);
        }
    }

    #[test]
    fn pasted_credentials_are_removed() {
        let key = format!(
            "{}{}",
            ["sk", "ant", "api03"].join("-"),
            "-A1b2C3d4A1b2C3d4A1b2C3d4A1b2"
        );
        assert_eq!(
            scrub(&format!("use key {key} please")),
            "use key [REDACTED] please"
        );
    }

    #[test]
    fn a_request_is_scrubbed_before_it_is_split() {
        let key = format!(
            "{}{}",
            ["sk", "proj"].join("-"),
            "-Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9"
        );
        let home = format!("{}straddler/x", users());
        for lead in [250, 254, 255] {
            for secret in [key.as_str(), home.as_str()] {
                let text = format!("{} {secret} tail", "a".repeat(lead));
                let (title, summary) = split_request(&text);
                let sent = [title.as_str(), summary.as_str()].concat();
                assert!(
                    !sent.contains("Zq9Zq9") && !sent.contains("straddler"),
                    "{lead}: {sent}"
                );
                assert_eq!(
                    title.chars().count(),
                    limits::MAX_TITLE_CHARS.min(sent.chars().count())
                );
            }
        }
    }

    #[test]
    fn clipping_keeps_the_server_limit() {
        let text = format!("{} {}someone", "x".repeat(10), users());
        assert_eq!(scrub_clipped(&text, 12).chars().count(), 12);
        assert_eq!(scrub_clipped("short", 12), "short");
    }
}
