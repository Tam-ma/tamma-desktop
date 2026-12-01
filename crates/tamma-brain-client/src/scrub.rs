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
//! 1. this computer's own home folder (`USERPROFILE` and `HOME`), matched exactly, ignoring case
//!    and slash style for Windows paths;
//! 2. the usual home locations of any user: macOS `/Users/<name>`, Linux `/home/<name>`, and
//!    Windows `X:\Users\<name>` in every spelling people paste (`\`, `\\` or `/`, any case,
//!    names with spaces, Git Bash `/c/Users/<name>` and WSL `/mnt/c/Users/<name>`, also inside
//!    `file:///…` addresses and `\\?\…` extended-length paths).
//!
//! A path is only rewritten where a path can start: at the start of the text, after a space, a
//! quote, a bracket, `=`, `:` (as in `host:/home/…`, but never a web address's `://`), `,`, `;`,
//! `*` or `|`, right after `file://` or `file:///`, or right after a Windows extended-length
//! prefix (`\\?\`, `//?/`). Web addresses
//! (`https://host/users/me`), API routes (`GET /users/me`) and files such as `/home/hero.tsx`
//! are left alone, and punctuation that ends a sentence is never consumed.
//!
//! [`split_request`] scrubs a whole request before cutting it into title and summary, so nothing
//! can slip through by straddling the cut. [`crate::protocol::IssueContext`] scrubs each field
//! again while serializing, so every caller (Desktop, CLI, chat, schedules) is covered.

use std::sync::OnceLock;

use regex::{Captures, Regex};

use crate::protocol::limits;

/// What a home folder is shortened to.
pub const HOME: &str = "~";

/// One user-name word: no separators, quotes or brackets, and dots only inside it, so a
/// sentence-ending `.` or `!` stays in the text.
const WORD: &str = r#"[^\s\\/"'`<>|:*?,;()\[\]{}.!]+(?:\.[^\s\\/"'`<>|:*?,;()\[\]{}.!]+)*"#;
/// A further word of a Windows user name with spaces (`John Doe`): it starts with a capital, so
/// `C:\Users\alice and foo` is read as the user `alice` followed by ordinary words.
const NAME_WORD: &str =
    r#"(?-i:\p{Lu})[^\s\\/"'`<>|:*?,;()\[\]{}.!]*(?:\.[^\s\\/"'`<>|:*?,;()\[\]{}.!]+)*"#;
/// What may follow a whole Windows user name: a separator, whitespace, a closing quote or bracket,
/// punctuation, or the end of the text.
const NAME_END: &str = r#"(?:\\\\|\\|/|\s|["'`)\]}>.,;!?]|\z)"#;
/// A path separator as pasted: `\\` (escaped), `\` or `/`.
const SEP: &str = r"(?:\\\\|\\|/)";

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!()))
}

/// A Windows home in any case and slash style: the drive form `C:\Users\<name>`, Git Bash
/// `/c/Users/<name>` and WSL `/mnt/c/Users/<name>`. A name of up to three words (`John Doe`,
/// further words capitalised) is taken whole; otherwise only its first word.
fn windows_home() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        compile(&format!(
            r"(?i)(?:[a-z]:{SEP}|(?:/mnt)?/[a-z]/)users{SEP}(?:(?P<multi>{WORD}(?: {NAME_WORD}){{1,2}})(?P<after>{NAME_END})|{WORD})"
        ))
    })
}

/// macOS `/Users/<name>`. `Users` keeps its capital, so `/users/me` routes are left alone.
fn posix_users() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile(&format!(r"/Users/(?P<name>{WORD})")))
}

/// Linux `/home/<name>`, either with the path going on inside it (`/home/dana/x`) or as the bare
/// folder (`cd /home/dana`). A bare name with a dot is a file such as `/home/hero.tsx`, not a
/// home folder, and is left alone.
fn linux_home() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile(&format!(r"/home/(?P<name>{WORD})(?P<inside>/)?")))
}

/// Prefixes right after which a path starts: `file://` and `file:///` addresses, and Windows
/// extended-length paths (`\\?\C:\…`, as `canonicalize` returns them) in plain, slash and
/// escaped spelling.
const PATH_PREFIXES: &[&str] = &["file://", "file:///", r"\\?\", "//?/", r"\\\\?\\"];

/// Whether a path may start at byte `at`: the start of the text, after a space, a quote, an
/// opening bracket, a list/assignment mark or a `:` (`host:/home/…`, `PATH=…:/home/…`), or right
/// after one of [`PATH_PREFIXES`]. Never inside a word or a web address (`https://…`).
fn path_starts_at(text: &str, at: usize) -> bool {
    let before = &text[..at];
    match before.chars().next_back() {
        None => true,
        Some(c) if c.is_whitespace() || "\"'`([{<=,;*|".contains(c) => true,
        Some(':') => !text[at..].starts_with("//"),
        Some(_) => PATH_PREFIXES.iter().any(|p| {
            before
                .get(..before.len().saturating_sub(p.len()))
                .is_some_and(|rest| {
                    before.ends_with(p) && (rest.is_empty() || path_starts_at(text, rest.len()))
                })
        }),
    }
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

/// Replaces exact occurrences of `home` (as a whole path prefix) with `~`. Windows-style homes
/// also match in any case and with `/`, `\` or `\\` separators.
fn shorten_home(text: &str, home: &str) -> String {
    if home.is_empty() {
        return text.to_owned();
    }
    let windows = home.contains('\\') || home.as_bytes().get(1) == Some(&b':');
    let mut variants = vec![home.to_owned()];
    if windows {
        let parts: Vec<&str> = home.split(['\\', '/']).collect();
        let mut spellings: Vec<String> = ["\\", "/", "\\\\"].map(|sep| parts.join(sep)).into();
        // Git Bash (`/c/Users/…`) and WSL (`/mnt/c/Users/…`) spellings of a drive home.
        if let Some(drive) = parts[0].strip_suffix(':').filter(|d| d.len() == 1) {
            let rest = parts[1..].join("/");
            spellings.push(format!("/{drive}/{rest}"));
            spellings.push(format!("/mnt/{drive}/{rest}"));
        }
        for v in spellings {
            if !variants.contains(&v) {
                variants.push(v);
            }
        }
    }
    let mut out = text.to_owned();
    for variant in variants {
        // ASCII case folding keeps byte offsets identical between `hay` and `out`.
        let fold = |s: &str| {
            if windows {
                s.to_ascii_lowercase()
            } else {
                s.to_owned()
            }
        };
        let needle = fold(&variant);
        let mut next = String::with_capacity(out.len());
        let mut last = 0;
        let hay = fold(&out);
        let mut from = 0;
        while let Some(rel) = hay[from..].find(&needle) {
            let at = from + rel;
            let end = at + needle.len();
            if path_starts_at(&out, at) && segment_ends_at(&out, end) {
                next.push_str(&out[last..at]);
                next.push_str(HOME);
                last = end;
            }
            from = end;
        }
        next.push_str(&out[last..]);
        out = next;
    }
    out
}

/// Applies `re` only where a path may start, using `replace` for each accepted match.
fn replace_paths(
    text: &str,
    re: &Regex,
    replace: impl Fn(&Captures<'_>) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for caps in re.captures_iter(text) {
        let Some(m) = caps.get(0) else { continue };
        if m.start() < last || !path_starts_at(text, m.start()) {
            continue;
        }
        let Some(with) = replace(&caps) else { continue };
        out.push_str(&text[last..m.start()]);
        out.push_str(&with);
        last = m.end();
    }
    out.push_str(&text[last..]);
    out
}

/// Scrubs one piece of request text against the given local home folders (tests pass their own).
pub fn scrub_with_homes(text: &str, homes: &[&str]) -> String {
    let mut out = tamma_core::redact::redact_known_tokens(text);
    for home in homes {
        out = shorten_home(&out, home);
    }
    out = replace_paths(&out, windows_home(), |c| {
        Some(match (c.name("multi"), c.name("after")) {
            (Some(_), Some(after)) => [HOME, after.as_str()].concat(),
            _ => HOME.to_owned(),
        })
    });
    out = replace_paths(&out, posix_users(), |c| {
        // `/Users/Shared` is not anyone's home folder.
        (c.name("name")?.as_str() != "Shared").then(|| HOME.to_owned())
    });
    replace_paths(&out, linux_home(), |c| match c.name("inside") {
        Some(_) => Some([HOME, "/"].concat()),
        None => (!c.name("name")?.as_str().contains('.')).then(|| HOME.to_owned()),
    })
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
            (["C:", "Users", "John Doe."].join("\\"), "~.".to_owned()),
            (["C:", "Users", "John Doe,"].join("\\"), "~,".to_owned()),
            (
                ["C:", "Users", "John Doe\nnext"].join("\\"),
                "~\nnext".to_owned(),
            ),
            (
                [&["C:", "Users", "alice"].join("\\"), " and foo/bar"].concat(),
                "~ and foo/bar".to_owned(),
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
