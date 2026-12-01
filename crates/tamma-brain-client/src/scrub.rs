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
//! Home folders are recognised in two ways:
//! 1. the usual home locations of any user: macOS `/Users/<name>`, Linux `/home/<name>`, and
//!    Windows `C:\Users\<name>`, Git Bash `/c/Users/<name>` and WSL `/mnt/c/Users/<name>` in
//!    any case and with `\`, `\\` or `/` separators, also inside `file:///…` addresses and
//!    `\\?\…` extended-length paths. A Windows name is everything up to the next separator
//!    (any case or script, with spaces, dots or apostrophes); a name that ends the path takes up
//!    to four words, so ordinary words after it may go too: privacy wins over exact wording;
//! 2. this computer's own home folder (`USERPROFILE` and `HOME`), matched exactly but ignoring
//!    case (Unicode-aware) and, for Windows, slash style and Git Bash or WSL spelling.
//!
//! A path is only rewritten where a path can start: at the start of the text, after a space, a
//! quote, a bracket, `=`, `:` (as in `host:/home/…`, but never a web address's `://`), `,`, `;`,
//! `*` or `|`, or right after a `file:` prefix or a Windows extended-length prefix (`\\?\`,
//! `//?/`). Web addresses (`https://host/users/me`), API routes (`GET /users/me`) and files such
//! as `/home/hero.tsx` are left alone, and punctuation that ends a sentence is kept.
//!
//! [`split_request`] scrubs a whole request before cutting it into title and summary, so nothing
//! can slip through by straddling the cut. [`crate::protocol::IssueContext`] scrubs each field
//! again while serializing, so every caller (Desktop, CLI, chat, schedules) is covered.

use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};

use crate::protocol::limits;

/// What a home folder is shortened to.
pub const HOME: &str = "~";

/// Longest Windows user name taken whole when the path goes on after it (`C:\Users\<name>\…`).
const MAX_NAME_CHARS: usize = 64;
/// Most words taken from a Windows user name that ends the path (`C:\Users\John Doe.`). Names
/// such as `Maria De La Cruz` have four.
const MAX_TRAILING_WORDS: usize = 4;
/// Most path prefixes (`file:///`, `\\?\`, …) looked through before a path; a longer chain is
/// treated as a path start, so the check fails toward scrubbing and never recurses.
const MAX_PREFIX_CHAIN: usize = 8;

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!()))
}

/// The root of a home folder, up to where the user name starts:
/// * `win`: Windows `C:\Users\`, Git Bash `/c/Users/` and WSL `/mnt/c/Users/`, in any case and
///   with `\`, `\\` (escaped) or `/` separators;
/// * `mac`: macOS `/Users/`, keeping its capital so `/users/me` routes are left alone;
/// * `linux`: Linux `/home/`.
fn home_root() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        compile(
            r"(?P<win>(?i:(?:[a-z]:|(?:/mnt)?/[a-z])(?:\\\\|\\|/)users(?P<sep>\\\\|\\|/)))|(?P<mac>/Users/)|(?P<linux>/home/)",
        )
    })
}

/// Prefixes right after which a path starts: `file:` addresses (with an empty or `localhost`
/// host, any case) and Windows extended-length paths (`\\?\C:\…`, as `canonicalize` returns them)
/// in plain, slash and escaped spelling. Longer prefixes come first.
const PATH_PREFIXES: &[&str] = &[
    "file://localhost/",
    "file://localhost",
    "file:///",
    "file://",
    r"\\\\?\\",
    r"\\?\",
    "//?/",
];

/// Whether `text` ends with `suffix`, ignoring ASCII case.
fn ends_with_ascii_ci(text: &str, suffix: &str) -> bool {
    text.len() >= suffix.len()
        && text.is_char_boundary(text.len() - suffix.len())
        && text[text.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// Whether a path may start at byte `at`: the start of the text, after a space, a quote, an
/// opening bracket, a list/assignment mark or a `:` (`host:/home/…`, `PATH=…:/home/…`), or right
/// after one of [`PATH_PREFIXES`] that itself starts where a path can. Never inside a word or a
/// web address (`https://…`).
fn path_starts_at(text: &str, mut at: usize) -> bool {
    for _ in 0..MAX_PREFIX_CHAIN {
        let before = &text[..at];
        match before.chars().next_back() {
            None => return true,
            Some(c) if c.is_whitespace() || "\"'`([{<=,;*|".contains(c) => return true,
            Some(':') => return !text[at..].starts_with("//"),
            Some(_) => match PATH_PREFIXES.iter().find(|p| ends_with_ascii_ci(before, p)) {
                Some(prefix) => at -= prefix.len(),
                None => return false,
            },
        }
    }
    true
}

/// Whether byte `at` ends a path segment: the end of the text, a separator, or any character
/// that cannot continue a file or user name.
fn segment_ends_at(text: &str, at: usize) -> bool {
    text[at..].chars().next().is_none_or(|c| {
        !(c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
            || c == '.' && {
                // `…/alice.` ends a sentence; `…/alice.bak` continues the name.
                text[at + 1..]
                    .chars()
                    .next()
                    .is_none_or(|n| !(n.is_alphanumeric() || n == '_'))
            }
    })
}

/// Byte length of one word of a user name at the start of `s`: any script or case, with dots and
/// apostrophes inside (`Dr.`, `A.`, `O'Brien`); it ends at whitespace, a separator, a quote, a
/// bracket or clause punctuation.
fn word_len(s: &str) -> usize {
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
    end
}

/// Byte length of a user name that ends the path: up to `max_words` words joined by spaces or
/// tabs (never a line break). A `.` ending the last word ends the sentence and is kept.
fn trailing_name_len(s: &str, max_words: usize) -> usize {
    let mut end = 0;
    for n in 0..max_words {
        let start = if n == 0 {
            0
        } else {
            let gap = s[end..].len() - s[end..].trim_start_matches([' ', '\t']).len();
            if gap == 0 {
                break;
            }
            end + gap
        };
        let len = word_len(&s[start..]);
        if len == 0 {
            break;
        }
        end = start + len;
    }
    s[..end].trim_end_matches('.').len()
}

/// Byte length of a Windows user name at the start of `s`, where `sep` is the separator the
/// path uses after `Users` (`\`, `\\` or `/`). When that same separator follows within
/// [`MAX_NAME_CHARS`] on the same line, everything before it is the name, whatever its case,
/// script, spaces or punctuation (`john doe`, `Mary van der Berg`, `Dr. Smith`, `O'Brien`).
/// Otherwise the name ends the path and up to [`MAX_TRAILING_WORDS`] words are taken; ordinary
/// words after it may go too, which is preferred to leaking part of a name.
fn windows_name_len(s: &str, sep: &str) -> usize {
    for (count, (i, c)) in s.char_indices().enumerate() {
        if matches!(c, '\\' | '/') {
            // A different separator cannot be part of a Windows name: the name ended before it.
            if i > 0 && s[i..].starts_with(sep) {
                return i;
            }
            break;
        }
        if count == MAX_NAME_CHARS || c.is_control() || r#"<>:"|?*"#.contains(c) {
            break;
        }
    }
    trailing_name_len(s, MAX_TRAILING_WORDS)
}

/// Replaces each user's home folder in its usual location with `~`, keeping what follows it.
fn shorten_standard_homes(text: &str) -> String {
    let re = home_root();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut from = 0;
    while let Some(caps) = re.captures_at(text, from) {
        let Some(root) = caps.get(0) else { break };
        let rest = &text[root.end()..];
        let name = if !path_starts_at(text, root.start()) {
            0
        } else if caps.name("win").is_some() {
            windows_name_len(rest, caps.name("sep").map_or("/", |m| m.as_str()))
        } else {
            // Unix user names never hold whitespace, so one word is the whole name.
            let len = trailing_name_len(rest, 1);
            let name = &rest[..len];
            let bare = !rest[len..].starts_with('/');
            let keep = if caps.name("mac").is_some() {
                // `/Users/Shared` is not anyone's home folder.
                name == "Shared"
            } else {
                // A bare `/home/<x>` with a dot is a file such as `/home/hero.tsx`.
                bare && name.contains('.')
            };
            if keep {
                0
            } else {
                len
            }
        };
        if name == 0 {
            // Roots start with an ASCII byte, so the next byte is a character boundary.
            from = root.start() + 1;
            continue;
        }
        out.push_str(&text[last..root.start()]);
        out.push_str(HOME);
        last = root.end() + name;
        from = last;
    }
    out.push_str(&text[last..]);
    out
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

/// A pattern for `home` exactly, ignoring case (Unicode-aware, so `JOSÉ` matches `josé`).
/// Windows-style homes also match with `\`, `\\` or `/` separators and in their Git Bash
/// (`/c/…`) and WSL (`/mnt/c/…`) spellings.
fn home_pattern(home: &str) -> Option<Regex> {
    if home.is_empty() {
        return None;
    }
    let windows = home.contains('\\') || home.as_bytes().get(1) == Some(&b':');
    let pattern = if windows {
        let parts: Vec<&str> = home.split(['\\', '/']).collect();
        let sep = r"(?:\\\\|\\|/)";
        let rest = parts[1..]
            .iter()
            .map(|p| regex::escape(p))
            .collect::<Vec<_>>()
            .join(sep);
        let first = match parts[0]
            .strip_suffix(':')
            .filter(|d| d.chars().count() == 1)
        {
            Some(drive) => format!(
                "(?:{}|(?:/mnt)?/{})",
                regex::escape(parts[0]),
                regex::escape(drive)
            ),
            None => regex::escape(parts[0]),
        };
        if parts.len() > 1 {
            format!("{first}{sep}{rest}")
        } else {
            first
        }
    } else {
        regex::escape(home)
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .build()
        .ok()
}

/// Replaces whole-path occurrences of this computer's `home` with `~`.
fn shorten_home(text: &str, home: &str) -> String {
    let Some(re) = home_pattern(home) else {
        return text.to_owned();
    };
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut from = 0;
    while let Some(m) = re.find_at(text, from) {
        if path_starts_at(text, m.start()) && segment_ends_at(text, m.end()) {
            out.push_str(&text[last..m.start()]);
            out.push_str(HOME);
            last = m.end();
            from = last;
        } else {
            from = m.start() + text[m.start()..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out.push_str(&text[last..]);
    out
}

/// Scrubs one piece of request text against the given local home folders (tests pass their own).
pub fn scrub_with_homes(text: &str, homes: &[&str]) -> String {
    let mut out = tamma_core::redact::redact_known_tokens(text);
    // Usual locations first, so a longer name (`C:\Users\John Doe`) is never cut short by a
    // shorter local home (`C:\Users\John`).
    out = shorten_standard_homes(&out);
    for home in homes {
        out = shorten_home(&out, home);
    }
    out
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
            assert_eq!(
                scrub(&format!("{prefix}{u}alice/x")),
                format!("{prefix}~/x"),
                "{prefix}"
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
        assert_eq!(
            shorten_home(&format!("{mac}bot/b.rs"), &mac),
            format!("{mac}bot/b.rs")
        );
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
        // Unicode case folding: `JOSÉ GARCÍA` is `josé garcía`; a custom home such as `D:\Work\Über`.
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
