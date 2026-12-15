//! Home folders in free text become `~`, so a path keeps its project-relative part but never
//! carries a user name. Shared by log scrubbing ([`crate::redact::redact_personal`]) and the
//! request text sent to Tamma AI (`tamma_brain_client::scrub`).
//!
//! Home folders are recognised in two ways, and where both match the longest match wins:
//! 1. this computer's own home folder (`USERPROFILE` and `HOME`) is replaced wherever it
//!    appears (inside a web address, after any prefix, even inside a longer word). The text is
//!    read in layers: as written, then after each round of percent-decoding, backslash
//!    unescaping (`\\` halved once per round; `\u` and `\x` after an odd number of backslashes,
//!    `\/`, and a shell's `\ `, `\'`, `\$`) and quote unescaping (POSIX `'\''` and `'"'"'`, PowerShell
//!    backticks, `cmd.exe` carets) and HTML entity decoding (`&#39;`, `&amp;`), up to eight rounds,
//!    so an escape inside an escape (`%2520`, JSON holding a shell-escaped space) is read too.
//!    Two more chains read only quotes and whitespace after a backslash, and only JSON's
//!    backslash escapes, so a Windows path needing a later round keeps its backslashes. Every reading is normalised the
//!    same way (any run of `\` or `/` one separator, `+` a space, typographic and doubled
//!    apostrophes one `'`, Unicode decomposed and case-folded), and the home's forms (as given
//!    and percent-decoded, its real path with links resolved, without `\\?\` or `/private`
//!    prefixes, and a drive's Git Bash, admin-share and `C|` spellings) are found in each by plain
//!    substring search, then mapped back to the original bytes. Only a match followed by a letter
//!    or digit is skipped: that is another user's longer name, caught by the next rule when it is
//!    in a usual location;
//! 2. the usual home locations of any other user: macOS `/Users/<name>` (also under
//!    `/System/Volumes/Data`, `/private` or `/Volumes/<disk>`), Linux `/home/<name>` (also
//!    `/var/home`, `/export/home` and a WSL share `\\wsl$\<distro>\home`), and Windows homes in
//!    any case and with `\`, `\\` or `/` separators: `C:\Users\<name>` (also `C%3A` and `C|`),
//!    `Documents and Settings`, Git Bash `/c/Users/<name>`, Cygwin `/cygdrive/c/...`, WSL
//!    `/mnt/c/Users/<name>` and UNC shares (`\\server\c$\Users\<name>`, `\\?\UNC\...`), also
//!    inside `file:` addresses, editor links (`vscode://file/...`), `ssh://` and `sftp://`
//!    addresses and after `\\?\` or `\\.\` prefixes or a relative `../`. These are only rewritten
//!    where a path can start: at the start of the text and after anything but a letter, a digit,
//!    `.`, `/`, `\` or a web address's `://` (after a run of `-` or `+` only at the start of a
//!    line, as in a diff; after `_` or `~` only at the start of a line or after a space, bracket,
//!    quote or `*`, as in Markdown). Web addresses (`https://host/users/me`), API routes
//!    (`GET /users/me`) and source files such as `/home/hero.tsx` are left alone, unless the path
//!    follows `file:` or `host:`. They are found as written and in every decoded reading of rule
//!    1 too (`C%3A%5CUsers%5C<name>`, `\/Users\/<name>`, `/Users/John\ Doe`, `O\'Brien`,
//!    `O&#39;Brien`), where an escaped space is part of the name. A reading that dropped a
//!    shell's backslash before punctuation is not read for roots written with `\`, since `\.`
//!    there is a Windows separator before a dotted folder.
//!
//! A Windows name may hold almost any character, so it runs to the next separator, a character
//! Windows forbids in names, `;`, a line break, the start of a second path or the end of the
//! text (at most 255 characters). After a quote it ends at the closing quote, unless a separator
//! and an unmatched closing quote follow on the line, which shows the quote was inside the name;
//! after a bracket it ends at the matching closer, unless a separator and an unmatched closer
//! follow. A bare name that ends the path may take ordinary words after it with it: privacy wins
//! over exact wording. A Unix name is one word, but after a quote it runs through spaces to the
//! next `/` when the quote is still open there (`"/Users/John Doe/proj"`).
//!
//! In [`Rules::Logs`] a bare `/home/<x>` with nothing after it (`GET /home/about`) is left
//! alone, unless it is this computer's own home: logs are scrubbed of the known home first, so
//! the usual-location patterns are only a backstop there.

use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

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

/// Compiles one of this module's patterns, all built from constant expressions. A broken pattern
/// panics (and every home-scrubbing test with it) rather than falling back to one that matches
/// nothing and silently leaves home folders unscrubbed.
fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("home folder patterns are valid")
}

/// The root of a home folder, up to where the user name starts:
/// * `win`: Windows homes in any case and with `\`, `\\` (escaped) or `/` separators: the drive
///   form `C:\Users\` (also `C%3A` as in `file:///c%3A/...` and the legacy `C|`), Git Bash
///   `/c/Users/`, Cygwin `/cygdrive/c/Users/`, WSL `/mnt/c/Users/` and `/mnt/wsl/c/Users/`, and
///   UNC shares `\\server\c$\Users\`, `\\server\Users\`, `//server/...` (up to four folders
///   deep before `Users`), `\\?\UNC\server\...` and `\\.\UNC\server\...`; Windows XP's
///   `Documents and Settings` too; `sep` is the separator after `Users`;
/// * `mac`: macOS `/Users/`, keeping its capital so `/users/me` routes are left alone, also
///   under `/System/Volumes/Data`, `/private` and another volume (`/Volumes/<disk>`);
/// * `linux`: Linux `/home/`, also Fedora Atomic's `/var/home/`, Solaris' `/export/home/` and a
///   WSL distribution's `\\wsl$\<distro>\home\` (or `\\wsl.localhost\...`).
///
/// A separator may be escaped up to twice (`\\`, a `Debug`-printed path inside JSON).
fn home_root() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let sep = r"(?:\\{1,4}|/)";
        let segment = r#"[^\\/\s"'<>|:*?]+"#;
        let unc = r"(?:\\\\\\\\[?.]\\\\UNC\\\\|\\\\[?.]\\UNC\\|//[?.]/UNC/|\\\\\\\\|\\\\|//)";
        // A disk name neither starts nor ends with a space, so `cp /Volumes/Backup /Users/...`
        // stays two paths.
        let volume = r#"/Volumes/[^\\/\n\r"'<>|:*?\s](?:[^\\/\n\r"'<>|:*?]{0,62}[^\\/\n\r"'<>|:*?\s])?"#;
        compile(&format!(
            r"(?P<win>(?i:(?:(?-u:[a-z])(?::|%3a|\|){sep}|(?:/cygdrive|/mnt(?:/wsl)?)?/(?-u:[a-z]){sep}|{unc}{segment}{sep}(?:{segment}{sep}){{0,3}})(?:users|documents[ \x{{E000}}]and[ \x{{E000}}]settings)(?P<sep>{sep})))|(?P<mac>(?:/System/Volumes/Data|/private|{volume})?/Users/)|(?P<linux>(?:/var|/export)?/home/|(?i:{unc}wsl(?:\$|\.localhost){sep}{segment}{sep}home{sep}))"
        ))
    })
}

/// A drive root (`C:\`, `C:/`, `C%3A/`), ASCII letters only. Only these can start a second path
/// inside a Windows name that runs on: every other root starts with a separator, which ends the
/// name anyway.
fn drive_root() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile(r"(?-u:[A-Za-z])(?::|%3[aA])[\\/]"))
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

/// What comes right before a path, which decides where a Windows name may end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Opening {
    /// The closing quote or bracket, when a quote or bracket opened the path.
    close: Option<char>,
    /// The opening bracket, for brackets: inner pairs nest, so only the matching closer ends it.
    nest: Option<char>,
    /// After a `file:` prefix or `host:`, where `/home/<x>` is always a home folder.
    strict: bool,
}

impl Opening {
    /// The opening for the character `c` right before a path.
    fn after(c: char, strict: bool) -> Self {
        let (close, nest) = match c {
            '"' | '\'' | '`' | '_' | '~' => (Some(c), None),
            '\u{201C}' | '\u{201E}' => (Some('\u{201D}'), None),
            '\u{2018}' | '\u{201A}' => (Some('\u{2019}'), None),
            '\u{2039}' => (Some('\u{203A}'), None),
            '(' => (Some(')'), Some(c)),
            '[' => (Some(']'), Some(c)),
            '{' => (Some('}'), Some(c)),
            '\u{00AB}' => (Some('\u{00BB}'), Some(c)),
            '\u{300C}' => (Some('\u{300D}'), Some(c)),
            '\u{300E}' => (Some('\u{300F}'), Some(c)),
            '\u{3010}' => (Some('\u{3011}'), Some(c)),
            '\u{FF08}' => (Some('\u{FF09}'), Some(c)),
            _ => (None, None),
        };
        Self {
            close,
            nest,
            strict,
        }
    }
}

/// Whether `c` ends a line (or the text, for `None`).
fn breaks_line(c: Option<char>) -> bool {
    c.is_none_or(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

/// Schemes whose address names a path on a host: `file://myhost/home/...`,
/// `ssh://deploy@host/home/...`.
const HOST_SCHEMES: &[&str] = &["file", "ssh", "sftp", "scp", "rsync", "vscode-remote"];

/// Most bytes looked back through for the scheme of an address before a path.
const MAX_ADDRESS_BYTES: usize = 256;

/// Where the address ending `before` starts, when it is one whose path is a local or remote file
/// path: a [`HOST_SCHEMES`] address with a host (`ssh://deploy@host`), or an editor link
/// (`vscode://file`, `cursor://file`, any scheme), also before a drive (`vscode://file/c:/`). Only the last [`MAX_ADDRESS_BYTES`] bytes are
/// read, so the check stays linear.
fn address_start(before: &str) -> Option<usize> {
    let mut from = before.len().saturating_sub(MAX_ADDRESS_BYTES);
    while !before.is_char_boundary(from) {
        from += 1;
    }
    let tail = &before[from..];
    let mark = tail.rfind("://")?;
    // A drive path follows the host after one `/`: `vscode://file/c:/...`.
    let host = &tail[mark + 3..];
    let host = host.strip_suffix('/').unwrap_or(host);
    if host.is_empty()
        || host.contains(|c: char| {
            c.is_whitespace() || c.is_control() || r#"/\"'`<>|()[]{}"#.contains(c)
        })
    {
        return None;
    }
    let scheme_len = tail[..mark]
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        .count();
    // A scheme starts with a letter: a diff's `+` before it is not part of it.
    let scheme =
        tail[mark - scheme_len..mark].trim_start_matches(|c: char| !c.is_ascii_alphabetic());
    // `git+ssh` and `svn+ssh` are `ssh` too.
    let last = scheme.rsplit('+').next().unwrap_or(scheme);
    let known = HOST_SCHEMES.iter().any(|s| last.eq_ignore_ascii_case(s));
    // An editor link's host is `file`; a web address with a host called `file` is not one.
    let web = ["http", "https"]
        .iter()
        .any(|w| scheme.eq_ignore_ascii_case(w));
    let editor = host.eq_ignore_ascii_case("file") && !web;
    (!scheme.is_empty() && (known || editor)).then(|| from + mark - scheme.len())
}

/// Where a path may start at byte `at`: `None` inside a word, a longer path or a web address
/// (`https://...`); otherwise what opened it. A path starts at the start of the text and after
/// any character but a letter, a digit, `.`, `/`, `\` or `://`; after a run of `-` or `+` only at
/// the start of a line (a diff), and after a run of `_` or `~` only at the start of a line or
/// after a space, a bracket, a quote or `*` (Markdown). [`PATH_PREFIXES`] are looked through, and
/// so are `file:` before `//server/...`, a file or remote address with a host
/// ([`address_start`]) and the `../` (or `~/../`) a relative path climbs with. The loop is
/// bounded, never recursive.
fn path_context(text: &str, mut at: usize) -> Option<Opening> {
    let mut strict = false;
    for _ in 0..MAX_PREFIX_CHAIN {
        let before = &text[..at];
        let Some(c) = before.chars().next_back() else {
            return Some(Opening::after(' ', strict));
        };
        if let Some(prefix) = PATH_PREFIXES.iter().find(|p| ends_with_ascii_ci(before, p)) {
            strict |= prefix.starts_with("file");
            at -= prefix.len();
            continue;
        }
        if let Some(start) = address_start(before) {
            strict = true;
            at = start;
            continue;
        }
        if let Some(mut rest) = before.strip_suffix("..") {
            // A relative path climbing to a home folder: `../Users/bob`, `~/../../home/bob`.
            while let Some(r) = rest.strip_suffix("../").or_else(|| rest.strip_suffix("./")) {
                rest = r;
            }
            rest = rest.strip_suffix("~/").unwrap_or(rest);
            let prev = rest.chars().next_back();
            if prev.is_some_and(|p| p.is_alphanumeric() || matches!(p, '.' | '/' | '\\')) {
                return None;
            }
            at = rest.len();
            continue;
        }
        let prev = before[..before.len() - c.len_utf8()].chars().next_back();
        return match c {
            ':' if !text[at..].starts_with("//") => Some(Opening::after(c, true)),
            ':' if ends_with_ascii_ci(before, "file:") => {
                strict = true;
                at -= "file:".len();
                continue;
            }
            // A diff line, also with no space after its marks (`+++/Users/...`).
            '-' | '+' => breaks_line(before.trim_end_matches(c).chars().next_back())
                .then(|| Opening::after(c, strict)),
            // The letter of an escape (`\n`, `\\t` in nested JSON) ends what came before.
            'n' | 't' | 'r' | 'b' | 'f' if prev == Some('\\') => Some(Opening::after(' ', strict)),
            '_' | '~' => {
                // Markdown emphasis or strike-through: a run (`_`, `__`, `~~`) at the start of a
                // line, after a space, or inside brackets, quotes or bold (`(~~`, `**_`).
                let prev = before.trim_end_matches(c).chars().next_back();
                (breaks_line(prev)
                    || prev.is_some_and(|p| {
                        p.is_whitespace()
                            || matches!(
                                p,
                                '(' | '[' | '{' | '*' | '"' | '\'' | '`' | '<' | '>' | '|'
                            )
                    }))
                .then(|| Opening::after(c, strict))
            }
            c if c.is_alphanumeric() || matches!(c, ':' | '.' | '/' | '\\') => None,
            c => Some(Opening::after(c, strict)),
        };
    }
    Some(Opening::after(' ', strict))
}

/// The closing quotes and brackets a Unix name never runs through.
const UNIX_NAME_STOPS: &str = "\u{2018}\u{201C}\u{201D}\u{201A}\u{201E}\u{00AB}\u{00BB}\u{2039}\u{203A}\u{300C}\u{300D}\u{300E}\u{300F}\u{3010}\u{3011}\u{FF08}\u{FF09}";

/// Byte length of a Unix user name at the start of `s`: one word (Unix names hold no
/// whitespace), with dots and apostrophes inside (`john.doe`, `o'brien`, and PowerShell's
/// `o''brien`). It ends at whitespace, a separator, a quote, a bracket or clause punctuation; a
/// `.` ending it ends the sentence and is kept.
fn unix_name_len(s: &str) -> usize {
    let mut end = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '\''
            && end > 0
            && s[i + 1..].starts_with('\'')
            && s[i + 2..].chars().next().is_some_and(char::is_alphanumeric)
        {
            chars.next();
            end = i + 2;
            continue;
        }
        let apostrophe = matches!(c, '\'' | '\u{2019}')
            && end > 0
            && chars.peek().is_some_and(|&(_, n)| n.is_alphanumeric());
        let stops = c.is_whitespace()
            || c.is_control()
            || r#"\/"'`<>|:*?,;()[]{}!"#.contains(c)
            || c == '\u{2019}'
            || UNIX_NAME_STOPS.contains(c);
        if stops && !apostrophe {
            break;
        }
        end = i + c.len_utf8();
    }
    s[..end].trim_end_matches('.').len()
}

/// A Unix name of `len` bytes at the start of `s`, run on through spaces to the next `/` when a
/// quote opened the path and does not close before it: `"/Users/John Doe/proj"`.
fn quoted_unix_name_len(s: &str, len: usize, open: Opening) -> usize {
    if len == 0 {
        return 0;
    }
    let Some(q) = open.close.filter(|_| open.nest.is_none()) else {
        return len;
    };
    if !matches!(q, '"' | '\'' | '`' | '\u{201D}' | '\u{2019}') || !s[len..].starts_with(' ') {
        return len;
    }
    let mut chars = s[len..].char_indices().take(MAX_NAME_CHARS).peekable();
    while let Some((i, c)) = chars.next() {
        if c == '/' {
            return s[..len + i].trim_end().len();
        }
        let apostrophe = c == '\'' && chars.peek().is_some_and(|&(_, n)| n.is_alphanumeric());
        if (c == q && !apostrophe)
            || c.is_control()
            || breaks_line(Some(c))
            || r#"\"`<>|*?:;"#.contains(c)
        {
            return len;
        }
    }
    len
}

/// `s[..end]` without the trailing dots and spaces Windows names never end with.
fn trim_windows_name(s: &str, end: usize) -> usize {
    s[..end]
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .len()
}

/// Byte length of a Windows user name at the start of `s`, for a path opened by `open`, in a path
/// whose separator after `Users` is `sep`. A Windows name may hold almost any character (spaces,
/// dots, commas, apostrophes, brackets, any script), so it runs to the first `\` or `/`, a
/// character Windows forbids in names (`<>:"|?*`), `;` (which joins paths in `PATH`), a line
/// break or the end of the text, at most [`MAX_NAME_CHARS`]. Then:
/// * after a quote, the name ends at the first closing quote not followed by a letter or digit,
///   unless a separator comes later, which shows that quote was part of the name
///   (`'C:\Users\James' Office\proj'`), or, for a name ending the path, an unmatched closing
///   quote comes later on the line (`'C:\Users\James' Office' and more`); PowerShell's doubled
///   `''` is always part of it;
/// * after a bracket, it ends at the matching closer, counting inner pairs
///   (`(C:\Users\Bob (Work)\x)`), unless a separator and an unmatched closer follow, which shows
///   the closer was part of the name (`(C:\Users\1) Bob\proj)`);
/// * otherwise ordinary words after a name that ends the path go too: privacy wins over exact
///   wording.
fn windows_name_len(s: &str, open: Opening, sep: char) -> usize {
    let quote = open.close.filter(|_| open.nest.is_none());
    let mut depth = 0usize;
    // Closing-quote candidates, in order; only the first few matter.
    let mut closes: Vec<usize> = Vec::new();
    let mut end = 0;
    let mut count = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if matches!(c, '\\' | '/') {
            let end = quote
                .and_then(|q| {
                    closes
                        .iter()
                        .copied()
                        .find(|&at| !quote_inside_name(s, at, i, q, c == sep))
                })
                .unwrap_or(i);
            return trim_windows_name(s, end);
        }
        if count >= MAX_NAME_CHARS
            || c.is_control()
            || matches!(c, '\u{2028}' | '\u{2029}' | ';')
            || r#"<>:"|?*"#.contains(c)
        {
            break;
        }
        let next = chars.peek().map(|&(_, n)| n);
        if quote == Some(c) {
            if c == '\'' && next == Some('\'') {
                chars.next();
                count += 2;
                end = i + 2;
                continue;
            }
            if !next.is_some_and(char::is_alphanumeric) && closes.len() < 8 {
                closes.push(i);
            }
        }
        if let (Some(opener), Some(closer)) = (open.nest, open.close) {
            if c == closer && depth == 0 {
                if !closer_inside_name(&s[i + c.len_utf8()..], opener, closer, sep) {
                    return trim_windows_name(s, i);
                }
            } else if c == closer {
                depth -= 1;
            } else if c == opener {
                depth += 1;
            }
        }
        count += 1;
        end = i + c.len_utf8();
    }
    // A name ending the path ends at its first closing quote; with more than one, at the first
    // with no unmatched closing quote after it.
    let close = match (quote, closes.as_slice()) {
        (Some(q), [_, _, ..]) => closes.iter().copied().find(|&at| {
            let (closers, opens, paired) = later_quotes(s, at, q, SHORT_LINE_CHARS);
            closers + opens == 0
                || if paired {
                    closers <= opens
                } else {
                    closers % 2 == 0
                }
        }),
        _ => closes.first().copied(),
    };
    trim_windows_name(s, close.unwrap_or(end))
}

/// Whether a bracket closer that would end a Windows name is part of it instead, from `rest`,
/// the text after it: the name goes on to a separator `sep` and an unmatched closer follows later
/// on the line, as in `(C:\Users\1) Bob\proj)`.
fn closer_inside_name(rest: &str, opener: char, closer: char, sep: char) -> bool {
    let mut to_sep = None;
    for (i, c) in rest.char_indices().take(MAX_NAME_CHARS) {
        if c == sep {
            to_sep = Some(i);
            break;
        }
        if matches!(c, '\\' | '/' | ';')
            || c == opener
            || c == closer
            || c.is_control()
            || breaks_line(Some(c))
            || r#"<>:"|?*"#.contains(c)
        {
            return false;
        }
    }
    let Some(at) = to_sep else { return false };
    let mut depth = 0usize;
    for c in rest[at..]
        .chars()
        .take(SHORT_LINE_CHARS)
        .take_while(|&c| !breaks_line(Some(c)))
    {
        if c == opener {
            depth += 1;
        } else if c == closer {
            if depth == 0 {
                return true;
            }
            depth -= 1;
        }
    }
    false
}

/// Characters of the rest of a line read to settle where a name that ends its path closes: short,
/// since it is read for each candidate closer.
const SHORT_LINE_CHARS: usize = 256;

/// The closing quotes (`close`) and their openers counted after the closing-quote candidate at
/// byte `at` of `s` on the same line (within `limit` characters), and whether the quote has
/// distinct openers. Runs of the quote (`~~`, `__`) count once, and quotes between two letters or
/// digits (`don't`, `O''Brien`) are apostrophes, not quotes.
fn later_quotes(s: &str, at: usize, close: char, limit: usize) -> (usize, usize, bool) {
    let openers: &[char] = match close {
        '\u{201D}' => &['\u{201C}', '\u{201E}'],
        '\u{2019}' => &['\u{2018}', '\u{201A}'],
        '\u{203A}' => &['\u{2039}'],
        _ => &[],
    };
    let line: Vec<char> = s[at..]
        .chars()
        .take(limit)
        .take_while(|&c| !breaks_line(Some(c)))
        .collect();
    let (mut closers, mut opens) = (0usize, 0usize);
    let mut i = line.iter().take_while(|&&c| c == close).count();
    while i < line.len() {
        let c = line[i];
        if c != close && !openers.contains(&c) {
            i += 1;
            continue;
        }
        let run = line[i..].iter().take_while(|&&n| n == c).count();
        let inside_word = i > 0
            && line[i - 1].is_alphanumeric()
            && line.get(i + run).is_some_and(|n| n.is_alphanumeric());
        if !inside_word {
            if c == close {
                closers += 1;
            } else {
                opens += 1;
            }
        }
        i += run;
    }
    (closers, opens, !openers.is_empty())
}

/// Whether the closing-quote candidate at byte `at` of `s`, before a separator at byte `sep`, is
/// part of the name, as in `'C:\Users\James' Office\proj'`. Later quotes on the same line
/// ([`later_quotes`]) decide when there are any: the candidate is inside the name when an
/// unmatched closing quote is left. With no later quote (a path whose quote never closes), an
/// apostrophe-like quote (`'`, U+2019, which names also hold) is inside the name when at most one
/// word stands between it and the separator (`'C:\Users\James' Office\proj`), or at most three
/// before the path's own separator (`same_sep`, `'C:\Users\James' Big Office\proj`), so a name
/// is never cut short; otherwise it closes the path, keeping the prose in
/// `` `C:\Users\alice` and the bug is in src/main.rs ``.
fn quote_inside_name(s: &str, at: usize, sep: usize, close: char, same_sep: bool) -> bool {
    let (closers, opens, paired) = later_quotes(s, at, close, 1024);
    if closers + opens == 0 && matches!(close, '\'' | '\u{2019}') {
        let words = s[at..sep]
            .trim_start_matches(close)
            .split_whitespace()
            .count();
        return words <= 1 || (same_sep && words <= 3);
    }
    if paired {
        closers > opens
    } else {
        closers % 2 == 1
    }
}

/// The Windows name of `len` bytes at byte `start` of `text`, cut before a second path that
/// starts inside it (`alice and C:\...`, `alice C%3A/...`), so that path is scrubbed on its own.
fn cut_at_next_drive(text: &str, start: usize, len: usize) -> usize {
    let tail = &text[start + len..];
    let window = start + len + tail.char_indices().nth(6).map_or(tail.len(), |(i, _)| i);
    let mut from = start;
    while let Some(m) = drive_root().find_at(&text[..window], from) {
        if m.start() >= start + len {
            break;
        }
        if path_context(text, m.start()).is_some() {
            return trim_windows_name(&text[start..], m.start() - start);
        }
        from = m.start() + 1;
    }
    len
}

/// Whether a bare `/home/<name>` names a source or asset file such as `/home/hero.tsx`: a
/// non-empty stem and a known extension in all lower or all upper case (`John.Swift` is a name).
fn is_file_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && (ext.chars().all(|c| !c.is_ascii_uppercase())
                || ext.chars().all(|c| !c.is_ascii_lowercase()))
            && FILE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
    })
}

/// Byte ranges of each user's home folder in its usual location (root and user name).
///
/// Without `backslash_roots` (a reading where a shell's `\.` or `\(` was already decoded, which
/// would join two Windows folders into one), a root written with a backslash is skipped.
fn standard_spans(text: &str, rules: Rules, backslash_roots: bool) -> Vec<Range<usize>> {
    let re = home_root();
    let mut spans = Vec::new();
    let mut from = 0;
    while let Some(caps) = re.captures_at(text, from) {
        let Some(root) = caps.get(0) else { break };
        let rest = &text[root.end()..];
        let skip = !backslash_roots && root.as_str().contains('\\');
        let name = match path_context(text, root.start()).filter(|_| !skip) {
            None => 0,
            Some(open) if caps.name("win").is_some() => {
                let sep = caps.name("sep").and_then(|m| m.as_str().chars().next());
                let len = windows_name_len(rest, open, sep.unwrap_or('\\'));
                cut_at_next_drive(text, root.end(), len)
            }
            Some(open) => {
                let len = quoted_unix_name_len(rest, unix_name_len(rest), open);
                let name = &rest[..len];
                let keep = if caps.name("mac").is_some() {
                    // `/Users/Shared` is not anyone's home folder.
                    name == "Shared"
                } else {
                    // A bare `/home/<x>.<ext>` with a known file extension is a file; in logs
                    // any bare `/home/<x>` may be a route (`GET /home/about`). A WSL share
                    // (`\\wsl$\<distro>\home\<x>`) is neither.
                    let share = root.as_str().starts_with('\\') || root.as_str().starts_with("//");
                    let bare = !share && !open.strict && !rest[len..].starts_with(['/', '\\']);
                    bare && (rules == Rules::Logs || is_file_name(name))
                };
                if keep {
                    0
                } else {
                    len
                }
            }
        };
        if name == 0 {
            from = root.start()
                + text[root.start()..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
            continue;
        }
        spans.push(root.start()..root.end() + name);
        // Search on from the end of the root: a second path inside a long name is still found.
        from = root.end();
    }
    spans
}

/// This computer's home folders: `USERPROFILE` (Windows) and `HOME`, both when set.
pub fn local_homes() -> Vec<String> {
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

/// Most rounds of decoding (percent, backslashes, quotes, HTML) applied to pasted text, so an
/// escape inside an escape (`%2520`, JSON holding `\\ ` or `\\'`) is read too. Each round halves
/// backslashes once, so this is also how many layers of backslash escaping are read. Each round
/// is linear, and the rounds stop as soon as one changes nothing.
const MAX_DECODE_ROUNDS: usize = 8;

/// One reading of pasted text: each character with the bytes of the original text it came from.
type Reading = Vec<(char, Range<usize>)>;

/// The bytes from the start of `a` to the end of `b`.
fn joined(a: &Range<usize>, b: &Range<usize>) -> Range<usize> {
    a.start.min(b.start)..a.end.max(b.end)
}

/// The value of the ASCII hex digit at `i`, if there is one.
fn hex_at(r: &[(char, Range<usize>)], i: usize) -> Option<u32> {
    r.get(i).and_then(|(c, _)| c.to_digit(16))
}

/// The byte written as `%XX` at `i`, if there is one.
fn percent_byte(r: &[(char, Range<usize>)], i: usize) -> Option<u8> {
    if r.get(i)?.0 != '%' {
        return None;
    }
    u8::try_from(hex_at(r, i + 1)? << 4 | hex_at(r, i + 2)?).ok()
}

/// A percent-encoded character at `i` (`%20`, `%c3%a9`, any hex case) and how many characters it
/// takes. An escaped byte that does not start a whole UTF-8 character (`%FF`, a cut sequence)
/// is U+FFFD on its own, so one bad escape never leaves the escapes after it encoded.
fn percent_char(r: &[(char, Range<usize>)], i: usize) -> Option<(char, usize)> {
    let lead = percent_byte(r, i)?;
    let whole = || {
        let len = match lead {
            0x00..=0x7f => 1,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return None,
        };
        let mut bytes = [lead, 0, 0, 0];
        for (k, slot) in bytes.iter_mut().enumerate().take(len).skip(1) {
            *slot = percent_byte(r, i + 3 * k)?;
        }
        let c = std::str::from_utf8(&bytes[..len]).ok()?.chars().next()?;
        Some((c, 3 * len))
    };
    Some(whole().unwrap_or(('\u{FFFD}', 3)))
}

/// One percent-decoding layer, or `None` when there is nothing to decode.
fn decode_percent(r: &[(char, Range<usize>)]) -> Option<Reading> {
    if !r.iter().any(|(c, _)| *c == '%') {
        return None;
    }
    let mut out = Vec::with_capacity(r.len());
    let mut changed = false;
    let mut i = 0;
    while i < r.len() {
        if let Some((c, n)) = percent_char(r, i) {
            out.push((c, joined(&r[i].1, &r[i + n - 1].1)));
            changed = true;
            i += n;
        } else {
            out.push(r[i].clone());
            i += 1;
        }
    }
    changed.then_some(out)
}

/// The JSON code unit `uXXXX` at `i`, if there is one.
fn json_unit(r: &[(char, Range<usize>)], i: usize) -> Option<u32> {
    if r.get(i)?.0 != 'u' {
        return None;
    }
    (1..=4).try_fold(0, |unit, k| Some(unit << 4 | hex_at(r, i + k)?))
}

/// The character of the JSON escape whose `u` is at `i` (a surrogate pair takes two escapes),
/// and the end of the escape.
fn json_escape(r: &[(char, Range<usize>)], i: usize) -> Option<(char, usize)> {
    let unit = json_unit(r, i)?;
    if (0xd800..0xdc00).contains(&unit) && r.get(i + 5).is_some_and(|(c, _)| *c == '\\') {
        if let Some(low) = json_unit(r, i + 6).filter(|u| (0xdc00..0xe000).contains(u)) {
            let c = char::from_u32(0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00))?;
            return Some((c, i + 11));
        }
    }
    Some((char::from_u32(unit).unwrap_or('\u{FFFD}'), i + 5))
}

/// The byte of a C-style escape whose letter or first digit is at `i`: `xHH` (C, Python, a
/// JavaScript string, bash's `$'...'`) or three octal digits (C, git's `core.quotePath`), with
/// the end of the escape and whether it was octal.
fn escaped_byte(r: &[(char, Range<usize>)], i: usize) -> Option<(u8, usize, bool)> {
    let (c, _) = r.get(i)?;
    if *c == 'x' {
        // Two hex digits make at most 0xFF.
        return Some((
            (hex_at(r, i + 1)? << 4 | hex_at(r, i + 2)?) as u8,
            i + 3,
            false,
        ));
    }
    let octal = |k: usize| r.get(k).and_then(|(c, _)| c.to_digit(8));
    let value = octal(i)? << 6 | octal(i + 1)? << 3 | octal(i + 2)?;
    Some((u8::try_from(value).ok()?, i + 3, true))
}

/// The character of a C-style byte escape at `i` (see [`escaped_byte`]), and the end of the
/// escape. Escapes that together spell one UTF-8 character (`\xc3\xa9`, `\303\251`) are that
/// character; a lone hex escape is its byte read as Latin-1. An octal escape counts only as part
/// of a whole UTF-8 character, so a Windows folder named with digits (`C:\Work\123`) stays.
fn byte_escape(r: &[(char, Range<usize>)], i: usize) -> Option<(char, usize)> {
    let (lead, first_end, octal) = escaped_byte(r, i)?;
    let len = match lead {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 0,
    };
    let whole = || {
        let mut bytes = [lead, 0, 0, 0];
        let mut end = first_end;
        for slot in bytes.iter_mut().take(len).skip(1) {
            // Each next escape takes exactly one backslash in this layer.
            if r.get(end)?.0 != '\\' {
                return None;
            }
            let (b, e, o) = escaped_byte(r, end + 1)?;
            if o != octal {
                return None;
            }
            *slot = b;
            end = e;
        }
        let c = std::str::from_utf8(&bytes[..len]).ok()?.chars().next()?;
        Some((c, end))
    };
    match (len > 0).then(whole).flatten() {
        Some(found) => Some(found),
        None if octal => None,
        None => Some((char::from(lead), first_end)),
    }
}

/// The length of the run of backslashes at `i`.
fn backslash_run(r: &[(char, Range<usize>)], i: usize) -> usize {
    r[i..].iter().take_while(|(c, _)| *c == '\\').count()
}

/// Pushes one backslash for each escaped pair (`\\`) in the run of `run` backslashes at `i`.
fn push_pairs(r: &[(char, Range<usize>)], i: usize, run: usize, out: &mut Reading) {
    for p in 0..run / 2 {
        out.push(('\\', joined(&r[i + 2 * p].1, &r[i + 2 * p + 1].1)));
    }
}

/// Which punctuation a backslash escapes in one decoding chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Punctuation {
    /// Any character but a letter, a digit or a line break (`\ `, `\$`, `\_`, `\(`): a shell
    /// command, Markdown or a JavaScript string.
    Shell,
    /// Only whitespace, quotes and `$` (`\ `, `\'`, `\"`, an admin share's `c\$`): keeps
    /// `\_work` and `\.cargo` Windows folders while a quote escaped beside them is read.
    Quotes,
    /// None: only JSON's escapes, so a Windows path needing a later round keeps its backslashes.
    Json,
}

impl Punctuation {
    /// Whether an odd backslash before `c` stands for `c` itself.
    fn unescapes(self, c: char) -> bool {
        match self {
            Punctuation::Shell => !c.is_alphanumeric() && !matches!(c, '\n' | '\r'),
            Punctuation::Quotes => matches!(c, ' ' | '\t' | '\'' | '`' | '$'),
            Punctuation::Json => false,
        }
    }
}

/// One backslash-unescaping layer, halving each run of backslashes exactly once: `\\` is one
/// backslash, and after an odd number of backslashes `\uXXXX` (any hex case, surrogate pairs) is
/// its character, `\xHH` and octal byte escapes are their bytes ([`byte_escape`]), and `\/` and
/// `\"` are themselves (JSON). An odd backslash before other punctuation is that character when
/// `punc` says so ([`Punctuation`]: `\ `, `\'`, `\$`, `\_`, as a shell, Markdown, Python `repr()`
/// or a JavaScript string writes it), and `shell_used` is set when [`Punctuation::Shell`] did
/// that. An even run before `u` is escaped backslashes and a plain `u`
/// (`C:\\Users\\ubbe1234`); a backslash before a letter or digit stays, as a Windows separator.
/// `None` when nothing changes.
fn decode_backslashes(
    r: &[(char, Range<usize>)],
    punc: Punctuation,
    shell_used: &mut bool,
) -> Option<Reading> {
    if !r.iter().any(|(c, _)| *c == '\\') {
        return None;
    }
    let mut out = Vec::with_capacity(r.len());
    let mut changed = false;
    let mut i = 0;
    while i < r.len() {
        if r[i].0 != '\\' {
            out.push(r[i].clone());
            i += 1;
            continue;
        }
        let run = backslash_run(r, i);
        let j = i + run;
        push_pairs(r, i, run, &mut out);
        changed |= run >= 2;
        if run % 2 == 1 {
            let last = &r[j - 1].1;
            if let Some((c, end)) = json_escape(r, j).or_else(|| byte_escape(r, j)) {
                out.push((c, joined(last, &r[end - 1].1)));
                changed = true;
                i = end;
                continue;
            }
            match r.get(j) {
                Some((c @ ('/' | '"'), range)) => {
                    out.push((*c, joined(last, range)));
                    changed = true;
                    i = j + 1;
                    continue;
                }
                Some((c, range)) if punc.unescapes(*c) => {
                    out.push((*c, joined(last, range)));
                    changed = true;
                    *shell_used |= punc == Punctuation::Shell;
                    i = j + 1;
                    continue;
                }
                _ => out.push(r[j - 1].clone()),
            }
        }
        i = j;
    }
    changed.then_some(out)
}

/// Characters PowerShell writes after a backtick to take them literally.
const POWERSHELL_ESCAPED: &[char] = &[
    ' ', '\'', '"', '`', '$', '(', ')', '[', ']', '{', '}', '&', ',', ';', '|', '@', '#',
];

/// Characters `cmd.exe` writes after a caret to take them literally.
const CMD_ESCAPED: &[char] = &['&', '|', '<', '>', '^'];

/// The original bytes of `pattern` written at `i`, if it is there.
fn pattern_at(r: &[(char, Range<usize>)], i: usize, pattern: &str) -> Option<Range<usize>> {
    let n = pattern.chars().count();
    let matches = r.len() >= i + n && r[i..i + n].iter().map(|(c, _)| *c).eq(pattern.chars());
    matches.then(|| joined(&r[i].1, &r[i + n - 1].1))
}

/// One quote-unescaping layer: POSIX `'\''` and `'"'"'` (as Python's `shlex.quote` writes it)
/// inside single quotes are an apostrophe, a PowerShell backtick before a space, quote, bracket
/// or other special character is that character, and so is a `cmd.exe` caret before one of
/// [`CMD_ESCAPED`] (`Bob ^& Alice`). It never touches a lone backslash, so
/// it is safe for Windows paths. `None` when nothing changes.
fn decode_quotes(r: &[(char, Range<usize>)]) -> Option<Reading> {
    if !r.iter().any(|(c, _)| matches!(c, '\'' | '`' | '^')) {
        return None;
    }
    let mut out = Vec::with_capacity(r.len());
    let mut changed = false;
    let mut i = 0;
    while i < r.len() {
        let c = r[i].0;
        let posix = (c == '\'')
            .then(|| {
                [r"'\''", r#"'"'"'"#]
                    .into_iter()
                    .find_map(|p| Some((pattern_at(r, i, p)?, p.len())))
            })
            .flatten();
        if let Some((range, len)) = posix {
            out.push(('\'', range));
            changed = true;
            i += len;
            continue;
        }
        if c == '^' {
            if let Some((n, range)) = r.get(i + 1).filter(|(n, _)| CMD_ESCAPED.contains(n)) {
                out.push((*n, joined(&r[i].1, range)));
                changed = true;
                i += 2;
                continue;
            }
        }
        if c == '`' {
            if let Some((n, range)) = r.get(i + 1).filter(|(n, _)| POWERSHELL_ESCAPED.contains(n)) {
                out.push((*n, joined(&r[i].1, range)));
                changed = true;
                i += 2;
                continue;
            }
        }
        out.push(r[i].clone());
        i += 1;
    }
    changed.then_some(out)
}

/// Named HTML entities read in pasted text: the ones a path or a name is escaped with.
const HTML_ENTITIES: &[(&str, char)] = &[
    ("amp;", '&'),
    ("apos;", '\''),
    ("quot;", '"'),
    ("lt;", '<'),
    ("gt;", '>'),
    ("nbsp;", ' '),
    ("rsquo;", '\u{2019}'),
];

/// The character of the HTML entity whose `&` is at `i` (`&#39;`, `&#x27;`, `&amp;`), and the
/// end of the entity. A numeric entity has at most seven digits, so the scan stays short.
fn html_entity(r: &[(char, Range<usize>)], i: usize) -> Option<(char, usize)> {
    if r.get(i + 1)?.0 == '#' {
        let hex = r.get(i + 2).is_some_and(|(c, _)| matches!(c, 'x' | 'X'));
        let (radix, from) = if hex { (16, i + 3) } else { (10, i + 2) };
        let mut value: u32 = 0;
        let mut k = from;
        while let Some(d) = r.get(k).and_then(|(c, _)| c.to_digit(radix)) {
            if k - from >= 7 {
                return None;
            }
            value = value * radix + d;
            k += 1;
        }
        if k == from || r.get(k)?.0 != ';' {
            return None;
        }
        return Some((char::from_u32(value).unwrap_or('\u{FFFD}'), k + 1));
    }
    HTML_ENTITIES.iter().find_map(|(name, c)| {
        pattern_at(r, i + 1, name).map(|_| (*c, i + 1 + name.chars().count()))
    })
}

/// One HTML-unescaping layer (`&#39;`, `&amp;`), or `None` when there is nothing to decode.
fn decode_html(r: &[(char, Range<usize>)]) -> Option<Reading> {
    if !r.iter().any(|(c, _)| *c == '&') {
        return None;
    }
    let mut out = Vec::with_capacity(r.len());
    let mut changed = false;
    let mut i = 0;
    while i < r.len() {
        if r[i].0 == '&' {
            if let Some((c, end)) = html_entity(r, i) {
                out.push((c, joined(&r[i].1, &r[end - 1].1)));
                changed = true;
                i = end;
                continue;
            }
        }
        out.push(r[i].clone());
        i += 1;
    }
    changed.then_some(out)
}

/// Calls `visit` with every reading of `text`: as written, then after each decoding layer
/// (percent, backslashes, quotes, HTML), repeated for up to [`MAX_DECODE_ROUNDS`] rounds or until
/// nothing changes, in up to three chains. The first reads every backslash escape a shell writes;
/// the others only quotes and whitespace after a backslash, and only JSON's escapes (`\uXXXX`,
/// `\/`, `\"`) ([`Punctuation`]). Dropping a backslash before punctuation is right for a shell
/// command but breaks a Windows path that needs another round (`\\\u00dc` in double JSON,
/// `\_work\John%2520Doe`), so the other chains run whenever the first did that. Each round halves
/// backslashes once, and each layer keeps the original bytes of every character, so the byte
/// maps compose; only the latest reading of a chain is kept.
///
/// `visit` is also told whether the reading lost a backslash before punctuation a shell escapes
/// ([`Punctuation::Shell`]), which may join two Windows folders into one.
fn for_each_reading(text: &str, mut visit: impl FnMut(&[(char, Range<usize>)], bool)) {
    let base: Reading = text
        .char_indices()
        .map(|(i, c)| (c, i..i + c.len_utf8()))
        .collect();
    visit(&base, false);
    if !text.contains(DECODE_STARTS) {
        return;
    }
    if decode_chain(&base, Punctuation::Shell, &mut visit) {
        decode_chain(&base, Punctuation::Quotes, &mut visit);
        decode_chain(&base, Punctuation::Json, &mut visit);
    }
}

/// The characters every decoding layer starts at: text without them has no decoded reading.
const DECODE_STARTS: [char; 6] = ['%', '\\', '\'', '`', '^', '&'];

/// Calls `visit` with the text of every decoded reading of `text` (each one [`for_each_reading`]
/// visits after the text as written), so a caller reads escapes with the same decoder.
pub fn for_each_decoded(text: &str, mut visit: impl FnMut(&str)) {
    // Callers ask this of every word, so it returns before building a reading.
    if !text.contains(DECODE_STARTS) {
        return;
    }
    let mut first = true;
    for_each_reading(text, |reading, _| {
        if !std::mem::take(&mut first) {
            visit(&reading.iter().map(|(c, _)| *c).collect::<String>());
        }
    });
}

/// Applies percent, backslash (unescaping `punc`), quote and HTML decoding to `base`, round
/// after round, visiting each new reading. Returns whether a shell-only backslash escape was
/// decoded.
fn decode_chain(
    base: &[(char, Range<usize>)],
    punc: Punctuation,
    visit: &mut impl FnMut(&[(char, Range<usize>)], bool),
) -> bool {
    let mut current: Option<Reading> = None;
    let mut shell_used = false;
    for _ in 0..MAX_DECODE_ROUNDS {
        let mut changed = false;
        for step in 0..4 {
            let reading = current.as_deref().unwrap_or(base);
            let next = match step {
                0 => decode_percent(reading),
                1 => decode_backslashes(reading, punc, &mut shell_used),
                2 => decode_quotes(reading),
                _ => decode_html(reading),
            };
            if let Some(next) = next {
                visit(&next, shell_used);
                current = Some(next);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    shell_used
}

/// Folds case for matching: lower case, with the full folds lower case misses.
fn fold(c: char, out: &mut impl FnMut(char)) {
    for l in c.to_lowercase() {
        match l {
            '\u{df}' => {
                out('s');
                out('s');
            }
            '\u{17f}' => out('s'),
            '\u{3c2}' => out('\u{3c3}'),
            l => out(l),
        }
    }
}

/// One reading normalised for matching, with the original bytes each part came from: any run of
/// `\` or `/` is one `/` (taking the bytes of its last separator, so `file:///` keeps its
/// slashes), `+` is a space, typographic apostrophes and runs of apostrophes are one `'`, then
/// the text is canonically decomposed (NFD: a precomposed accent and a combining one are the
/// same) and case-folded. Every reading is normalised the same way, so a character that came
/// out of an escape (`\u2019`, `%2B`) is treated like a typed one.
struct CanonicalView {
    /// The normalised text.
    text: String,
    /// For each byte of `text`, the index of its part in `from`.
    owner: Vec<u32>,
    /// For each part, the original bytes it came from.
    from: Vec<Range<usize>>,
    /// For each part, where it starts counting a whole run of separators (a separator part's
    /// `from` holds only the last one).
    lead: Vec<usize>,
}

impl CanonicalView {
    fn new(reading: &[(char, Range<usize>)]) -> Self {
        let mut chars: Vec<(char, u32)> = Vec::with_capacity(reading.len());
        let mut from: Vec<Range<usize>> = Vec::with_capacity(reading.len());
        let mut lead: Vec<usize> = Vec::with_capacity(reading.len());
        for (c, range) in reading {
            let c = match c {
                '+' => ' ',
                '\u{2018}' | '\u{2019}' => '\'',
                c => *c,
            };
            match (c, chars.last()) {
                ('\\' | '/', Some(&('/', part))) => from[part as usize] = range.clone(),
                ('\\' | '/', _) => {
                    chars.push(('/', from.len() as u32));
                    from.push(range.clone());
                    lead.push(range.start);
                }
                ('\'', Some(&('\'', part))) => {
                    let part = part as usize;
                    from[part] = joined(&from[part], range);
                }
                _ => {
                    let part = from.len() as u32;
                    from.push(range.clone());
                    lead.push(range.start);
                    if c.is_ascii() {
                        // ASCII has no decomposition and folds to its lower case.
                        chars.push((c.to_ascii_lowercase(), part));
                    } else {
                        unicode_normalization::char::decompose_canonical(c, |d| {
                            fold(d, &mut |f| chars.push((f, part)));
                        });
                    }
                }
            }
        }
        // Canonical order: combining marks in a run sorted by combining class.
        // ASCII has combining class 0, so it is checked without the table.
        let class = |c: char| {
            if c.is_ascii() {
                0
            } else {
                unicode_normalization::char::canonical_combining_class(c)
            }
        };
        let mut k = 0;
        while k < chars.len() {
            let run = chars[k..]
                .iter()
                .take_while(|(c, _)| class(*c) != 0)
                .count();
            if run > 1 {
                chars[k..k + run].sort_by_key(|(c, _)| class(*c));
            }
            k += run.max(1);
        }
        let mut text = String::with_capacity(chars.len());
        let mut owner = Vec::with_capacity(chars.len());
        for (c, part) in chars {
            text.push(c);
            owner.extend(std::iter::repeat_n(part, c.len_utf8()));
        }
        Self {
            text,
            owner,
            from,
            lead,
        }
    }

    /// Original byte ranges of every occurrence of `needle` (itself normalised) that is not
    /// followed by a letter, a digit or a combining mark (`/home/al` is not `/home/alice`). A hit
    /// covers the original bytes of every part inside it, wherever reordering put them. A needle
    /// written with a leading `//` (a UNC home, see [`home_forms`]) is searched without it and
    /// takes the whole run of separators before it, so `//server/...` leaves no stray `/`.
    fn spans_of(&self, needle: &str, spans: &mut Vec<Range<usize>>) {
        let (needle, whole_run) = match needle.strip_prefix('/') {
            Some(rest) if rest.starts_with('/') => (rest, true),
            _ => (needle, false),
        };
        let mut at = 0;
        while let Some(found) = self.text[at..].find(needle) {
            let start = at + found;
            let end = start + needle.len();
            let next = self.text[end..].chars().next();
            let joined_on = next.is_some_and(|n| {
                n.is_alphanumeric() || unicode_normalization::char::is_combining_mark(n)
            });
            if !joined_on {
                let part = self.owner[start] as usize;
                let mut first = self.from[part].clone();
                if whole_run {
                    first.start = self.lead[part];
                }
                let span = self.owner[start..end]
                    .iter()
                    .fold(first, |acc, &part| joined(&acc, &self.from[part as usize]));
                spans.push(span);
            }
            at = start + self.text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
}

/// The normalised text of `path` as written (not decoded).
fn normalised(path: &str) -> String {
    let reading: Reading = path
        .char_indices()
        .map(|(i, c)| (c, i..i + c.len_utf8()))
        .collect();
    CanonicalView::new(&reading).text
}

/// Every normalised form under which this computer's `home` may appear in pasted text. The
/// search is by substring, so a form also covers longer spellings that contain it (`\\?\C:\...`,
/// `/mnt/c/...`, `/private/var/...`, `/System/Volumes/Data/...`, `file:` addresses):
/// * the value as given and, when it exists on disk, its canonical path (symbolic links
///   resolved, so `/var/...` and `/private/var/...` both count), each as written and
///   percent-decoded (a home that itself holds `%20`);
/// * without a `\\?\`, `\\.\` or `\\?\UNC\` prefix, `/private` (before `var`, `tmp` or `etc`) or
///   `/System/Volumes/Data`;
/// * for a drive home `C:\...`: its Git Bash spelling `/c/...`, its admin share `c$/...` and the
///   legacy `file:///C|/...` spelling.
///
/// A UNC home (`\\server\...`, `\\?\UNC\server\...`) is marked with a leading `//`, which a
/// normalised text never holds, so its match takes the whole run of separators before the server.
fn home_forms(home: &str) -> Vec<String> {
    let mut raw = vec![home.to_owned()];
    if let Ok(real) = std::fs::canonicalize(home) {
        raw.push(real.to_string_lossy().into_owned());
    }
    let mut values = Vec::new();
    for value in raw {
        let reading: Reading = value
            .char_indices()
            .map(|(i, c)| (c, i..i + c.len_utf8()))
            .collect();
        if let Some(decoded) = decode_percent(&reading) {
            values.push(decoded.iter().map(|(c, _)| *c).collect::<String>());
        }
        values.push(value);
    }
    let mut forms: Vec<String> = Vec::new();
    for value in values {
        let unc = value
            .chars()
            .take(2)
            .filter(|c| matches!(c, '\\' | '/'))
            .count()
            == 2;
        let mut form = normalised(&value);
        while form.ends_with('/') {
            form.pop();
        }
        for prefix in ["/?/unc/", "/./unc/"] {
            if let Some(rest) = form.strip_prefix(prefix) {
                form = format!("/{rest}");
            }
        }
        for prefix in ["/?/", "/./"] {
            if let Some(rest) = form.strip_prefix(prefix) {
                form = rest.to_owned();
            }
        }
        if let Some(rest) = form.strip_prefix("/system/volumes/data/") {
            form = format!("/{rest}");
        }
        let private = form.strip_prefix("/private/").is_some_and(|rest| {
            ["var", "tmp", "etc"]
                .iter()
                .any(|dir| rest == *dir || rest.starts_with(&format!("{dir}/")))
        });
        if private {
            form = form["/private".len()..].to_owned();
        }
        let mut drive = form.chars();
        if let (Some(d), Some(':'), Some('/')) = (drive.next(), drive.next(), drive.next()) {
            if d.is_ascii_alphabetic() {
                let rest = &form[3..];
                forms.push(format!("/{d}/{rest}"));
                forms.push(format!("{d}$/{rest}"));
                forms.push(format!("{d}|/{rest}"));
            }
        }
        if unc && form.starts_with('/') {
            form.insert(0, '/');
        }
        forms.push(form);
    }
    forms.retain(|f| f.chars().count() >= 3 && f.contains('/'));
    forms.sort();
    forms.dedup();
    forms
}

/// A private-use character standing for whitespace that came out of an escape (`\ `, `%20`,
/// `\u0020`), so a name holding it runs on as one word: an escaped space is part of a name, never
/// the end of a path.
const ESCAPED_SPACE: char = '\u{E000}';

/// Whether each byte of `text` follows an odd number of backticks on its line, so is inside a
/// Markdown code span (one forward pass).
///
/// A code span opens with a run of backticks after no letter or digit and before text, and closes
/// at the next run of the same length (`` ``a ` b`` ``); the closing run's own bytes count as
/// inside, so a backtick there is read as a closer, not an escape. Each backtick is read once.
fn inside_code_spans(text: &str) -> Vec<bool> {
    let mut inside = vec![false; text.len() + 1];
    let mut open: Option<usize> = None;
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        if breaks_line(Some(c)) {
            open = None;
        }
        inside[i] = open.is_some();
        if c != '`' {
            continue;
        }
        let run = 1 + text[i + 1..].bytes().take_while(|&b| b == b'`').count();
        for k in 1..run {
            chars.next();
            inside[i + k] = open.is_some();
        }
        // An opener follows no letter or digit and comes before text: a PowerShell escape
        // (``John` Doe``, ``O`'Brien``) follows a name character.
        let opens = !text[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
            && text[i + run..]
                .chars()
                .next()
                .is_some_and(|n| !n.is_whitespace());
        open = match open {
            Some(n) if n == run => None,
            Some(n) => Some(n),
            None if opens => Some(run),
            None => None,
        };
    }
    inside[text.len()] = open.is_some();
    inside
}

/// The text of `reading` as read for usual home locations. A whitespace character is itself when
/// typed and [`ESCAPED_SPACE`] when it came out of an escape. A character that came out of a
/// PowerShell backtick escape (``` `) ```, ``` `, ```, ``` ` ```) is often a Markdown code span
/// closing instead (`` (`C:\Users\alice`) and more ``): where the backtick closes a code span
/// (`code` from [`inside_code_spans`]) it ends the path (a line break). Otherwise a ticked space is
/// part of the name only when the next word goes on to a separator (``/Users/John` Doe/proj``),
/// and ends the path otherwise. Linear: whether a separator lies ahead in the word is found in
/// one backward pass.
fn reading_text(text: &str, reading: &[(char, Range<usize>)], code: &[bool]) -> String {
    let ticked = |(c, range): &(char, Range<usize>)| {
        range.len() != c.len_utf8() && text[range.clone()].starts_with('`')
    };
    let mut separator_ahead = Vec::new();
    if reading
        .iter()
        .any(|item| item.0.is_whitespace() && ticked(item))
    {
        separator_ahead = vec![false; reading.len() + 1];
        for (i, (c, _)) in reading.iter().enumerate().rev() {
            separator_ahead[i] =
                !c.is_whitespace() && (matches!(c, '/' | '\\') || separator_ahead[i + 1]);
        }
    }
    let mut out = String::with_capacity(reading.len());
    for (i, item) in reading.iter().enumerate() {
        let (c, range) = item;
        let ticked = ticked(item);
        out.push(if ticked && code[range.start] {
            '\n'
        } else if !c.is_whitespace() || range.len() == c.len_utf8() || breaks_line(Some(*c)) {
            *c
        } else if !ticked || separator_ahead[i + 1] {
            ESCAPED_SPACE
        } else {
            '\n'
        });
    }
    out
}

/// Byte ranges of the original `text` of every usual home location ([`standard_spans`]) found in
/// its decoded `reading`: `C%3A%5CUsers%5Cbob`, `\/Users\/bob`, `/Users/John\ Doe`, `O\'Brien`.
/// In a reading that lost a shell-escaped backslash (`shell_used`), roots written with a
/// backslash are skipped.
fn reading_spans(
    text: &str,
    reading: &[(char, Range<usize>)],
    code: &[bool],
    shell_used: bool,
    rules: Rules,
    spans: &mut Vec<Range<usize>>,
) {
    let decoded = reading_text(text, reading, code);
    let found = standard_spans(&decoded, rules, !shell_used);
    if found.is_empty() {
        return;
    }
    let starts: Vec<usize> = decoded.char_indices().map(|(i, _)| i).collect();
    for span in found {
        let first = starts.partition_point(|&s| s < span.start);
        let last = starts.partition_point(|&s| s < span.end);
        if first < last {
            spans.push(joined(&reading[first].1, &reading[last - 1].1));
        }
    }
}

/// Byte ranges of every home folder found in a decoded reading of `text` ([`for_each_reading`]):
/// this computer's home folders, in any of their [`home_forms`], wherever they start (inside a
/// web address, after any prefix, inside a longer word), each reading normalised the same way;
/// and every other user's home in a usual location ([`reading_spans`]). Only an occurrence of
/// this computer's home followed by a letter, digit or combining mark is skipped: that is another
/// user's longer name, still caught by [`standard_spans`] when it is in a usual location.
fn decoded_spans(text: &str, forms: &[String], rules: Rules) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    if forms.is_empty() && !text.contains(DECODE_STARTS) {
        return spans;
    }
    // Only read for a character that came out of a backtick escape, so empty without one.
    let code = if text.contains('`') {
        inside_code_spans(text)
    } else {
        Vec::new()
    };
    let mut first = true;
    for_each_reading(text, |reading, shell_used| {
        if !forms.is_empty() {
            let view = CanonicalView::new(reading);
            for form in forms {
                view.spans_of(form, &mut spans);
            }
        }
        if !std::mem::take(&mut first) {
            reading_spans(text, reading, &code, shell_used, rules, &mut spans);
        }
    });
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

/// How strictly a usual home location is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rules {
    /// Text a person wrote: any `/home/<x>` that is not a known source file is a home.
    Request,
    /// Log lines: a bare `/home/<x>` with nothing after it is left (a route such as
    /// `GET /home/about`), since this computer's own home was already found by value.
    Logs,
}

/// Home folder scrubbing against a fixed set of this computer's homes.
#[derive(Debug, Clone, Default)]
pub struct Homes {
    forms: Vec<String>,
    /// Only other users' homes as written are found ([`Homes::as_written`]).
    as_written: bool,
}

impl Homes {
    /// Scrubs against these homes (each in all its [`home_forms`]).
    pub fn new(homes: &[&str]) -> Self {
        let mut forms: Vec<String> = homes
            .iter()
            .flat_map(|home| home_forms(home.trim()))
            .collect();
        forms.sort();
        forms.dedup();
        Homes {
            forms,
            as_written: false,
        }
    }

    /// Finds no home of this computer's, and other users' homes only as written, never in a
    /// decoded reading: for a caller that decodes the text itself afterwards and needs each
    /// encoded path left whole until then.
    pub fn as_written() -> Self {
        Homes {
            forms: Vec::new(),
            as_written: true,
        }
    }

    /// This computer's homes ([`local_homes`]), read once.
    pub fn local() -> &'static Homes {
        static LOCAL: OnceLock<Homes> = OnceLock::new();
        LOCAL.get_or_init(|| {
            let homes = local_homes();
            Homes::new(&homes.iter().map(String::as_str).collect::<Vec<_>>())
        })
    }

    /// `text` with every home folder replaced by [`HOME`]; borrowed when there is none.
    pub fn scrub<'a>(&self, text: &'a str, rules: Rules) -> std::borrow::Cow<'a, str> {
        let mut spans = standard_spans(text, rules, true);
        if !self.as_written {
            spans.extend(decoded_spans(text, &self.forms, rules));
        }
        if spans.is_empty() {
            std::borrow::Cow::Borrowed(text)
        } else {
            std::borrow::Cow::Owned(replace_spans(text, spans))
        }
    }
}

/// Scrubs one piece of request text against the given local home folders (tests pass their
/// own): known credentials first, then home folders under [`Rules::Request`].
pub fn scrub_with_homes(text: &str, homes: &[&str]) -> String {
    let out = crate::redact::redact_known_tokens(text);
    Homes::new(homes).scrub(&out, Rules::Request).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_decoded_reading_is_visited_with_byte_escapes_and_bad_escapes_read() {
        let readings = |text: &str| {
            let mut seen = Vec::new();
            for_each_decoded(text, |t| seen.push(t.to_owned()));
            seen
        };
        assert_eq!(readings("a%2Fb"), ["a/b"]);
        assert!(readings("plain").is_empty());
        // Quote layers alone: a POSIX `'"'"'` and a PowerShell backtick.
        assert_eq!(readings(r#"it'"'"'s"#), ["it's"]);
        assert_eq!(readings("a` b"), ["a b"]);
        // Every escape form a remote reply's prose is read through.
        for text in [r"a\u002fb", r"a\/b", r"a\x2fb", "a%252Fb"] {
            assert!(readings(text).iter().any(|t| t == "a/b"), "{text}");
        }
        // A bad escape is U+FFFD on its own: the escapes after it are still read.
        assert_eq!(readings("%FF%2Fb"), ["\u{FFFD}/b"]);
    }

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
        assert_eq!(
            scrub_with_homes(&format!("see {mac}/proj/a.rs, not {mac}bot/b.rs"), &[&mac]),
            // `danabot` is another user's home folder, removed whole.
            "see ~/proj/a.rs, not ~/b.rs"
        );
        // This computer's own home goes wherever it appears, with no path or word boundary.
        let odd = "/srv/people/dana";
        for (text, want) in [
            ("at /srv/people/dana.", "at ~."),
            (
                "https://example.test/srv/people/dana/x",
                "https://example.test~/x",
            ),
            // Followed by a letter or digit: another, longer name, not this computer's home.
            ("x/srv/people/dana2", "x/srv/people/dana2"),
            ("/SRV/People/DANA/x", "~/x"),
        ] {
            assert_eq!(scrub_with_homes(text, &[odd]), want);
        }
        let deep = ["C:", "Users", "dana q"].join("\\");
        for pasted in [
            ["c%3A", "Users", "dana q", "r"].join("/"),
            format!(r"\\?\{}", ["C:", "Users", "dana q", "r"].join("\\")),
            format!(r"\\.\{}", ["C:", "Users", "dana q", "r"].join("\\")),
            format!("FILE:///{}", ["C:", "USERS", "DANA Q", "r"].join("/")),
            format!("xx{}", ["C:", "Users", "dana q", "r"].join("\\\\")),
        ] {
            let out = scrub_with_homes(&pasted, &[&deep]);
            assert!(!out.to_lowercase().contains("dana"), "{pasted} -> {out}");
        }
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

    #[test]
    fn drive_letters_are_ascii_only() {
        // The long s and the Kelvin sign fold to ASCII letters under Unicode case rules; they are
        // not drive letters, and scanning past them never splits a character.
        for text in [
            "\u{17F}:\\Users\\x y",
            "\u{212A}:\\Users\\x y",
            "/\u{17F}/Users/x",
        ] {
            assert_eq!(scrub(text), text);
        }
        assert_eq!(scrub("x \u{212A}:/Users/qz"), "x \u{212A}:~");
        // Percent-decoded, `%3A` is that same `host:` colon before a macOS home.
        assert_eq!(scrub("\u{212A}%3A/Users/x"), "\u{212A}%3A~");
    }

    #[test]
    fn this_computers_home_is_removed_in_every_escape() {
        let u = users();
        let win = |parts: &[&str]| parts.join("\\");
        let check = |home: &str, texts: &[String], names: &[&str]| {
            for text in texts {
                let out = scrub_with_homes(text, &[home]);
                for name in names {
                    assert!(!out.contains(name), "{name} in {out:?} (from {text:?})");
                }
                assert!(out.contains('~'), "{text:?} -> {out:?}");
            }
        };
        let john = win(&["C:", "Users", "John Doe"]);
        check(
            &john,
            &[
                format!("cd /c{u}John\\ Doe/proj"),
                format!("/mnt/c{u}John\\ Doe/proj"),
                format!("file:///C:{u}John%20Doe/proj"),
                ["C:", "Users", "John Doe", "proj"].join(r"\\\\"),
                "C%3a%5cUsers%5cJohn%20Doe%5cproj".into(),
                format!(r"\\HOST\c$\{}", ["Users", "John Doe", "proj"].join("\\")),
                format!(r"\\?\UNC\HOST\c$\{}", ["Users", "John Doe", "p"].join("\\")),
            ],
            &["John", "Doe"],
        );
        let mac = format!("{u}John Doe");
        check(
            &mac,
            &[
                format!("cd {u}John\\ Doe/proj"),
                format!("vscode://file{u}John%20Doe/proj"),
                format!("{}\\/proj", ["", "Users", "John Doe"].join("\\/")),
            ],
            &["John", "Doe"],
        );
        let odd = "/srv/people/John Doe";
        check(
            odd,
            &[
                "/srv/people/John\\ Doe/proj".into(),
                "file:///srv/people/John%20Doe/proj".into(),
            ],
            &["John", "Doe"],
        );
        let work = win(&["D:", "Work", "John Doe"]);
        check(
            &work,
            &[
                "file:///D:/Work/John%20Doe/proj".into(),
                format!(r"\\HOST\d$\{}", ["Work", "John Doe", "proj"].join("\\")),
            ],
            &["John", "Doe"],
        );
        let obrien = win(&["C:", "Users", "O'Brien"]);
        check(
            &obrien,
            &[
                format!("cd /c{u}O\\'Brien/proj"),
                format!("'/mnt/c{u}O'\\''Brien/proj'"),
                format!("/c{u}O%27Brien/x"),
                win(&["C:", "Users", "O\u{2019}Brien", "x"]),
            ],
            &["Brien"],
        );
        check(
            "/home/o'brien",
            &[
                "cd /home/o\\'brien/x".into(),
                "'/home/o'\\''brien/x'".into(),
            ],
            &["brien"],
        );
        let unc = format!(r"\\{}", ["fileserver", "profiles", "alice"].join("\\"));
        check(
            &unc,
            &[
                format!(
                    r"\\?\UNC\{}",
                    ["fileserver", "profiles", "alice", "x"].join("\\")
                ),
                "//fileserver/profiles/alice/x".into(),
                "file://fileserver/profiles/alice/x".into(),
            ],
            &["alice", "fileserver"],
        );
        check("/home/alice", &[r"\/home\/alice\/x".into()], &["alice"]);
        let alice = format!("{u}alice");
        check(
            &alice,
            &[format!("x {}", ["", "Users", "alice", "x"].join(r"\/"))],
            &["alice"],
        );
        // A longer name that merely starts with this computer's home is another user's.
        assert_eq!(
            scrub_with_homes("see https://docs.test/home/alice", &["/home/al"]),
            "see https://docs.test/home/alice"
        );
    }

    /// Escapes inside escapes (JSON holding shell escapes, percent-encoded percent signs) and
    /// escaped spellings of `+` and typographic apostrophes are read like typed ones.
    #[test]
    fn escapes_inside_escapes_are_read() {
        let u = users();
        let win = |parts: &[&str]| parts.join("\\");
        let check = |home: &str, texts: &[String], names: &[&str]| {
            for text in texts {
                let out = scrub_with_homes(text, &[home]);
                for name in names {
                    assert!(!out.contains(name), "{name} in {out:?} (from {text:?})");
                }
                assert!(out.contains('~'), "{text:?} -> {out:?}");
            }
        };
        // JSON wrapping shell escapes: `\\ `, `\\'`, `'\\''` and `\\$`.
        let mac = format!("{u}John Doe");
        check(
            &mac,
            &[
                format!(r#"{{"cmd":"cd {u}John\\ Doe"}}"#),
                format!(r#"{{"cmd":"cd {u}John\\ Doe/x"}}"#),
            ],
            &["John", "Doe"],
        );
        let obrien = win(&["C:", "Users", "O'Brien"]);
        check(
            &obrien,
            &[
                format!(r#"{{"cmd":"cd /c{u}O\\'Brien/x"}}"#),
                format!(r#"{{"cmd":"cd '/mnt/c{u}O'\\''Brien/x'"}}"#),
                format!(r#"{{"cmd":"cd /c{u}O\u2019Brien"}}"#),
                format!("cd /c{u}O%E2%80%99Brien"),
                format!("cd /c{u}O%25E2%2580%2599Brien"),
            ],
            &["Brien"],
        );
        let work = win(&["D:", "Work", "John Doe"]);
        check(
            &work,
            &[r#"{"p":"//HOST/d\\$/Work/John\\ Doe/x"}"#.into()],
            &["John", "Doe"],
        );
        // Percent wrapping percent, and JSON wrapping percent.
        let odd = "/srv/people/John Doe";
        check(
            odd,
            &[
                "file:///srv/people/John%2520Doe/x".into(),
                r"/srv/people/John\u002520Doe/x".into(),
                r#"{"p":"/srv/people/John\\u0020Doe"}"#.into(),
            ],
            &["John", "Doe"],
        );
        // A home's `+` matches a typed, escaped or encoded `+` and a space.
        let plus = "/srv/people/Jo+Annq";
        check(
            plus,
            &[
                "/srv/people/Jo+Annq/x".into(),
                "/srv/people/Jo Annq/x".into(),
                "/srv/people/Jo%2BAnnq/x".into(),
                "/srv/people/Jo%2bAnnq/x".into(),
                r"/srv/people/Jo\+Annq/x".into(),
                r"/srv/people/Jo\u002bAnnq/x".into(),
                r#"{"p":"/srv/people/Jo\\+Annq"}"#.into(),
            ],
            &["Annq"],
        );
        check(
            "/srv/people/Jo Annq",
            &[
                "/srv/people/Jo%2BAnnq/x".into(),
                r"/srv/people/Jo\u002BAnnq/x".into(),
            ],
            &["Annq"],
        );
        // A home with a typographic apostrophe matches a plain or escaped one.
        check(
            "/home/o\u{2019}brienq",
            &[
                "/home/o'brienq/x".into(),
                r"/home/o\u2019brienq/x".into(),
                r"/home/o\'brienq/x".into(),
            ],
            &["brienq"],
        );
        // `\u` is an escape only after an odd number of backslashes: `\\u` is an escaped
        // backslash and a name starting with `u`.
        let ub = win(&["C:", "Users", "ubbe1234 O'Brien"]);
        check(
            &ub,
            &[
                ["C:", "Users", r"ubbe1234 O\u0027Brien"].join(r"\\"),
                ["C:", "Users", r"ubbe1234 O\u0027Brien", "x"].join(r"\\"),
            ],
            &["ubbe1234", "Brien"],
        );
        // A `\u` escape after a separator that is not an escape (`\_`) is still decoded.
        let jose = win(&["D:", "Work", "_alice Jos\u{e9}"]);
        check(
            &jose,
            &[
                r"D:\Work\_alice Jos\u00e9".into(),
                r"D:\Work\_alice Jos\u00E9\x".into(),
            ],
            &["alice", "Jos"],
        );
        // A home that itself holds `%20` matches it written either way.
        check(
            "/srv/people/qz%20wv",
            &[
                "/srv/people/qz%20wv/x".into(),
                "/srv/people/qz wv/x".into(),
                "/srv/people/qz%2520wv/x".into(),
            ],
            &["qz", "wv"],
        );
    }

    /// Shell decoding halves backslashes and drops one before punctuation; a path that needs
    /// another JSON or percent round is still read, in the chain without shell decoding.
    #[test]
    fn shell_decoding_never_breaks_a_later_round() {
        let check = |home: &str, text: &str, names: &[&str]| {
            let out = scrub_with_homes(text, &[home]);
            for name in names {
                assert!(!out.contains(name), "{name} in {out:?} (from {text:?})");
            }
            assert!(out.contains('~'), "{text:?} -> {out:?}");
        };
        // Double JSON with `\u`: the escape follows an odd run only once both layers are read.
        for name in [
            "\u{dc}berq",
            "\u{633}\u{627}\u{631}\u{629}",
            "\u{738b}\u{82b3}",
            "Bq\u{1f600}Zv",
        ] {
            let home = ["C:", "Users", name].join("\\");
            let text = json_string(&json_ascii(&format!("{home}\\proj")));
            let out = scrub_with_homes(&text, &[&home]);
            assert_no_tokens(name, &text, &out);
            assert_no_tokens(&json_string(&json_ascii(name)), &text, &out);
            assert!(out.contains('~'), "{text:?} -> {out:?}");
        }
        // A separator before a segment starting with punctuation survives a later round.
        for lead in ["_", ".", "-", "(", "$", "@", "~"] {
            let dir = format!("{lead}work");
            let home = ["D:", &dir, "John Doe"].join("\\");
            let raw = ["D:", &dir, "John%2520Doe", "proj"].join("\\");
            let json = ["D:", &dir, r"John\u002520Doe", "proj"].join(r"\\");
            check(&home, &raw, &["John", "Doe"]);
            check(&home, &json, &["John", "Doe"]);
        }
        let home = ["C:", "Users", "_alice O'Brien"].join("\\");
        let text = ["C:", "Users", r"_alice O\u002527Brien", "proj"].join(r"\\");
        check(&home, &text, &["alice", "Brien"]);
    }

    /// POSIX quoting as Python's `shlex.quote` writes it (`'"'"'`, also inside JSON), PowerShell
    /// backtick escapes, and a UNC home pasted with forward slashes.
    #[test]
    fn shlex_and_powershell_quoting_are_read() {
        let u = users();
        let obrien = format!("{u}O'Brien");
        for text in [
            format!(r#"cd '{u}O'"'"'Brien/proj'"#),
            format!(r#"{{"cmd":"cd '{u}O'\"'\"'Brien/proj'"}}"#),
        ] {
            let out = scrub_with_homes(&text, &[&obrien]);
            assert!(!out.contains("Brien"), "{text:?} -> {out:?}");
        }
        let work = ["D:", "Work", "John Doe"].join("\\");
        let text = ["cd D:", "Work", "John` Doe", "proj"].join("\\");
        assert_eq!(scrub_with_homes(&text, &[&work]), "cd ~\\proj");
        let quoted = ["D:", "Work", "O'Brien"].join("\\");
        let text = ["D:", "Work", "O`'Brien", "x"].join("\\");
        assert_eq!(scrub_with_homes(&text, &[&quoted]), "~\\x");
        let unc = format!(r"\\{}", ["fs1", "profiles", "alice"].join("\\"));
        assert_eq!(
            scrub_with_homes("see //fs1/profiles/alice/proj", &[&unc]),
            "see ~/proj"
        );
        assert_eq!(
            scrub_with_homes(r"see \\fs1\profiles\alice\proj", &[&unc]),
            r"see ~\proj"
        );
        // A Unix home keeps `file:///`: only UNC homes take the whole run.
        assert_eq!(
            scrub_with_homes("file:///srv/people/dana/x", &["/srv/people/dana"]),
            "file://~/x"
        );
    }

    /// Quote escapes (`'\''`, `'"'"'`, PowerShell backticks) are read in both chains, so they
    /// work on Windows paths that the chain without shell backslash decoding is needed for.
    #[test]
    fn quote_escapes_are_read_on_windows_paths() {
        let check = |home: &str, text: &str, names: &[&str]| {
            let out = scrub_with_homes(text, &[home]);
            for name in names {
                assert!(!out.contains(name), "{name} in {out:?} (from {text:?})");
            }
            assert!(out.contains('~'), "{text:?} -> {out:?}");
        };
        let john = ["D:", "_work", "John Doe"].join("\\");
        check(
            &john,
            &["cd D:", "_work", "John` Doe", "proj"].join("\\"),
            &["John", "Doe"],
        );
        let obrien = ["D:", "_work", "O'Brien"].join("\\");
        for quoted in [r#"O'"'"'Brien"#, r"O'\''Brien"] {
            let text = format!("cd '{}'", ["D:", "_work", quoted, "proj"].join("\\"));
            check(&obrien, &text, &["Brien"]);
        }
        let users = ["C:", "Users", "_O'Brien"].join("\\");
        let text = format!(
            r#"{{"cmd":"'{}'"}}"#,
            ["C:", "Users", r#"_O'\"'\"'Brien"#, "proj"].join(r"\\")
        );
        check(&users, &text, &["Brien"]);
        // Quoting that also needs a later percent round, after a `_` segment.
        let two = ["D:", "_work", "O'Brien Doe"].join("\\");
        for quoted in [r#"O'"'"'Brien%2520Doe"#, "O`'Brien%2520Doe"] {
            let text = format!("cd '{}'", ["D:", "_work", quoted, "proj"].join("\\"));
            check(&two, &text, &["Brien", "Doe"]);
        }
        // Double JSON with a non-ASCII name and `shlex.quote` quoting.
        let uber = ["C:", "Users", "\u{dc}berq O'Brien"].join("\\");
        let shell = format!(
            "cd '{}'",
            ["C:", "Users", "\u{dc}berq O'\"'\"'Brien", "proj"].join("\\")
        );
        let text = json_string(&json_ascii(&shell));
        check(&uber, &text, &["berq", "Brien"]);
        // PowerShell escapes brackets with a backtick too.
        let bracket = ["D:", "_work", "John[1]"].join("\\");
        check(
            &bracket,
            &["D:", "_work", "John`[1`]", "x"].join("\\"),
            &["John"],
        );
    }

    /// A single layer of backslash escaping (an unquoted shell command, Python `repr()`, a
    /// JavaScript string) halves `\\` once: the escaped separator before a `_` segment is kept.
    #[test]
    fn one_backslash_layer_is_halved_once() {
        let check = |home: &str, text: &str, names: &[&str]| {
            let out = scrub_with_homes(text, &[home]);
            for name in names {
                assert!(!out.contains(name), "{name} in {out:?} (from {text:?})");
            }
            assert!(out.contains('~'), "{text:?} -> {out:?}");
        };
        let alice = ["C:", "Users", "_alice John Doe"].join("\\");
        let text = format!(
            "cd {}",
            ["C:", "Users", r"_alice\ John\ Doe", "proj"].join(r"\\")
        );
        check(&alice, &text, &["alice", "John", "Doe"]);
        let obrien = ["C:", "Users", "_O'Brien"].join("\\");
        let text = format!("'{}'", ["C:", "Users", r"_O\'Brien", "proj"].join(r"\\"));
        check(&obrien, &text, &["Brien"]);
        let work = ["D:", "_work", "John Doe"].join("\\");
        for text in [
            format!("cd {}", ["D:", "_work", r"John\ Doe", "proj"].join(r"\\")),
            format!(
                r"cd \\\\HOST\\d\$\\{}",
                ["_work", r"John\ Doe", "proj"].join(r"\\")
            ),
            format!(
                "cd {}",
                ["D:", "_work", r"John\ Doe", "proj"].join("%5C%5C")
            ),
        ] {
            check(&work, &text, &["John", "Doe"]);
        }
        let unc = format!(r"\\{}", ["fs1", "_profiles", "John Doe"].join("\\"));
        let text = format!(
            r"cd \\\\{}",
            ["fs1", "_profiles", r"John\ Doe", "proj"].join(r"\\")
        );
        check(&unc, &text, &["John", "Doe"]);
        // Double JSON around a shell-escaped apostrophe and a non-ASCII name.
        let uber = ["C:", "Users", "_\u{dc}berq O'Brien"].join("\\");
        let shell = ["C:", "Users", r"_\u{dc}berq O\'Brien", "proj"].join(r"\\");
        let shell = shell.replace(r"\u{dc}", "\u{dc}");
        let text = json_string(&json_ascii(&shell));
        check(&uber, &text, &["berq", "Brien"]);
    }

    /// Each round halves backslashes once, so six layers of escaping are read: a shell-escaped
    /// path inside JSON three times, and a JSON path inside JSON five times.
    #[test]
    fn deeply_nested_escapes_are_read() {
        let home = ["C:", "Users", "_O'Brien Doe"].join("\\");
        let shell = ["C:", "Users", r"_O\'Brien\ Doe", "proj"].join(r"\\");
        let mut text = shell;
        for _ in 0..3 {
            text = json_string(&text);
        }
        let out = scrub_with_homes(&text, &[&home]);
        assert!(
            !out.contains("Brien") && !out.contains("Doe"),
            "{text:?} -> {out:?}"
        );
        let uber = ["C:", "Users", "_\u{dc}berq"].join("\\");
        let mut text = json_ascii(&format!("{uber}\\proj"));
        for _ in 0..5 {
            text = json_string(&text);
        }
        let out = scrub_with_homes(&text, &[&uber]);
        assert!(!out.contains("berq"), "{text:?} -> {out:?}");
    }

    /// A match covers every original character it was built from, even after canonical
    /// reordering moved a combining mark from the middle of the text to the end of the match.
    #[test]
    fn reordered_combining_marks_are_replaced_whole() {
        // `e` + acute (class 230) + dot below (class 220) sorts to `e`, dot below, acute.
        let home = "/srv/people/bqe\u{323}\u{301}";
        for text in [
            "/srv/people/bq\u{e9}\u{323}/x",
            "/srv/people/bqe\u{301}\u{323}/x",
            "/srv/people/bqe\u{323}\u{301}/x",
        ] {
            assert_eq!(scrub_with_homes(text, &[home]), "~/x", "{text:?}");
        }
    }

    /// `file:///` keeps its slashes before `~`, as for other users' homes, and `/private` is only
    /// dropped from `/private/var`, `/private/tmp` and `/private/etc`.
    #[test]
    fn file_addresses_and_private_prefixes_keep_their_shape() {
        assert_eq!(
            scrub_with_homes("open file:///srv/people/dana/x", &["/srv/people/dana"]),
            "open file://~/x"
        );
        let forms = home_forms("/private/variable/dana");
        assert!(
            forms.contains(&"/private/variable/dana".to_owned()),
            "{forms:?}"
        );
        assert!(!forms.contains(&"/variable/dana".to_owned()), "{forms:?}");
        let forms = home_forms("/private/var/dana");
        assert!(forms.contains(&"/var/dana".to_owned()), "{forms:?}");
        assert_eq!(
            scrub_with_homes("/variable/dana/x", &["/private/variable/dana"]),
            "/variable/dana/x"
        );
    }

    #[test]
    fn a_closing_quote_ends_the_path_before_later_prose() {
        let home = ["C:", "Users", "alice"].join("\\");
        for (open, close) in [
            ('`', '`'),
            ('\'', '\''),
            ('\u{201C}', '\u{201D}'),
            ('_', '_'),
        ] {
            let text = format!("My home is {open}{home}{close} and the bug is in src/main.rs");
            assert_eq!(
                scrub(&text),
                format!("My home is {open}~{close} and the bug is in src/main.rs")
            );
        }
        // An apostrophe inside the name still keeps it whole when the path closes later, and
        // when the quote never closes.
        let james = ["C:", "Users", "James' Office", "proj"].join("\\");
        assert_eq!(scrub(&format!("'{james}' ok")), "'~\\proj' ok");
        assert_eq!(scrub(&format!("'{james} ok")), "'~\\proj ok");
        let chris = ["C:", "Users", "Chris\u{2019} Laptop", "x"].join("\\");
        assert_eq!(scrub(&format!("\u{2018}{chris}")), "\u{2018}~\\x");
        // Two quoted paths: each closes at its own quote.
        assert_eq!(
            scrub(&format!("'{home}' and 'src/main.rs'")),
            "'~' and 'src/main.rs'"
        );
    }

    #[test]
    fn markdown_runs_open_a_path() {
        let home = ["C:", "Users", "alice"].join("\\");
        assert_eq!(scrub(&format!("~~{home}~~ fixed")), "~~~~~ fixed");
        assert_eq!(scrub(&format!("__{home}__ fixed")), "__~__ fixed");
        assert_eq!(scrub(&format!("~~{home}~~ see src/x")), "~~~~~ see src/x");
        for text in ["__/home/alice/x__", "~~/home/alice/x~~", "**/home/alice**"] {
            assert!(!scrub(text).contains("alice"), "{text}");
        }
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

        /// A Unix user name: letters with dots, dashes, underscores or apostrophes inside, in
        /// lower case or TitleCase, sometimes ending in a TitleCase file extension (`Kq.Ts`).
        fn unix_name(&mut self) -> String {
            if self.below(4) == 0 {
                let ext = FILE_EXTENSIONS[self.below(FILE_EXTENSIONS.len())];
                let (head, tail) = ext.split_at(1);
                if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_lowercase()) {
                    return format!("{}.{}{tail}", self.latin(2, 6), head.to_uppercase());
                }
            }
            let mut name = self.latin(1, 6).to_lowercase();
            if self.below(3) == 0 {
                name = name.to_uppercase();
            }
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
                ["D:", "Users", ""].join(sep),
                ["e:", "USERS", ""].join(sep),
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
        for root in [
            r"\\\\?\\C:\\Users\\",
            r"\\\\.\\C:\\Users\\",
            r"\\\\?\\UNC\\s1\\c$\\Users\\",
        ] {
            roots.push((root.to_owned(), "\\\\"));
        }
        // Mixed separators: the name ends at whichever comes next.
        roots.push((r"C:\Users/".to_owned(), "\\"));
        roots.push((r"C:/Users\".to_owned(), "/"));
        for root in [
            "//?/C:/Users/",
            "/c/Users/",
            "/mnt/c/users/",
            "file:///C:/Users/",
            "FILE:///c%3A/Users/",
            "file://localhost/C:/Users/",
            "file://s1/c$/Users/",
            "//./C:/Users/",
            "file:////s1/c$/Users/",
        ] {
            roots.push((root.to_owned(), "/"));
        }
        roots
    }

    /// Quotes and brackets a path is written in, with their closers.
    const PAIRS: &[(char, char)] = &[
        ('"', '"'),
        ('\'', '\''),
        ('`', '`'),
        ('\u{201C}', '\u{201D}'),
        ('\u{2018}', '\u{2019}'),
        ('\u{AB}', '\u{BB}'),
        ('\u{300C}', '\u{300D}'),
        ('\u{FF08}', '\u{FF09}'),
        ('(', ')'),
        ('[', ']'),
        ('{', '}'),
        ('_', '_'),
        ('~', '~'),
    ];

    /// One line per way of writing `root` + `name`: continuing, ending before each mark, inside
    /// each pair of quotes or brackets (also with PowerShell's `''`), as a diff line, and twice on
    /// one line. Lines never affect each other, so they are checked together.
    fn lines(root: &str, name: &str, sep: &str) -> String {
        let mut out = plain_lines(root, name, sep);
        let doubled = name.replace('\'', "''");
        out.push(format!("1 '{root}{doubled}' 9"));
        out.push(format!("1 '{root}{doubled}{sep}1234' 9"));
        out.join("\n")
    }

    /// [`lines`] without PowerShell's doubled quotes, for names already escaped another way.
    fn plain_lines(root: &str, name: &str, sep: &str) -> Vec<String> {
        let mut out = vec![format!("1 {root}{name}{sep}1234")];
        for end in ENDINGS {
            out.push(format!("1 {root}{name}{end} 9"));
        }
        for &(open, close) in PAIRS {
            out.push(format!("1 {open}{root}{name}{close} 9"));
            out.push(format!("1 {open}{root}{name}{sep}1234{close} 9"));
        }
        for mark in ['+', '-'] {
            out.push(format!("{mark}{root}{name}{sep}1234"));
            out.push(format!("{mark}{root}{name}"));
        }
        out.push(format!("1 {root}{name} and {root}{name}{sep}1234"));
        out.push(format!("PATH={root}{name};{root}{name}{sep}1234"));
        out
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
                for before in [
                    "",
                    "file://",
                    "FILE:///",
                    "host:",
                    "PATH=/bin:",
                    "\u{201C}",
                    "\u{AB}",
                    "\u{300C}",
                ] {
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
        // Fewer names than for other users' homes: every spelling is read in several layers.
        for _ in 0..30 {
            let name = generator.windows_name();
            for home in [
                ["C:", "Users", &name].join("\\"),
                ["D:", "Data", &name].join("\\"),
            ] {
                let lower = home.to_lowercase();
                let upper = home.to_uppercase();
                let slashed = lower.replace('\\', "/");
                let upper_slashed = home.to_uppercase().replace('\\', "/");
                let drive = home[..1].to_lowercase();
                let rest = home[3..].replace('\\', "/");
                let spellings = [
                    home.clone(),
                    lower.clone(),
                    upper,
                    slashed,
                    home.replace('\\', "\\\\"),
                    format!("/{drive}/{rest}"),
                    format!("/mnt/{drive}/{rest}"),
                    format!("file:///{}", home.replace('\\', "/")),
                    format!("FILE:///{}", upper_slashed),
                    format!("{drive}%3A/{rest}"),
                    format!(r"\\?\{home}"),
                    format!(r"\\.\{home}"),
                    format!("xx{lower}"),
                ]
                .map(|spelling| lines("", &spelling, "/"));
                // One scrub per home, so its pattern is compiled once.
                let text = spellings.join("\n");
                let out = scrub_with_homes(&text, &[&home]);
                assert_no_tokens(&name, &text, &out);
            }
            let unix = generator.unix_name();
            for home in [format!("/home/{unix}"), format!("/srv/Data/{unix}")] {
                let text = [
                    home.clone(),
                    home.to_uppercase(),
                    format!("file://{home}"),
                    format!("xx{home}"),
                ]
                .map(|spelling| lines("", &spelling, "/"))
                .join("\n");
                let out = scrub_with_homes(&text, &[&home]);
                assert_no_tokens(&unix, &text, &out);
            }
        }
    }

    /// Character spellings a pasted home may use, applied to the user name.
    fn pct(c: char) -> String {
        if c.is_ascii_alphanumeric() {
            c.into()
        } else {
            c.to_string().bytes().map(|b| format!("%{b:02X}")).collect()
        }
    }

    fn shell(c: char) -> String {
        if c.is_ascii() && !c.is_ascii_alphanumeric() {
            format!("\\{c}")
        } else {
            c.into()
        }
    }

    fn posix(c: char) -> String {
        if c == '\'' {
            r"'\''".into()
        } else {
            c.into()
        }
    }

    fn json_u(c: char) -> String {
        if c.is_ascii() {
            c.into()
        } else {
            let mut units = [0; 2];
            c.encode_utf16(&mut units)
                .iter()
                .map(|u| format!("\\u{u:04x}"))
                .collect()
        }
    }

    fn curly(c: char) -> String {
        if c == '\'' {
            '\u{2019}'.into()
        } else {
            c.into()
        }
    }

    fn upper(c: char) -> String {
        c.to_uppercase().collect()
    }

    fn plain(c: char) -> String {
        c.into()
    }

    /// Decomposed (NFD), as macOS file names and some editors write accents.
    fn nfd(c: char) -> String {
        use unicode_normalization::UnicodeNormalization;
        c.to_string().nfd().collect()
    }

    /// Percent-encoded with hex digits in mixed case.
    fn pct_mixed(c: char) -> String {
        if c.is_ascii_alphanumeric() {
            return c.into();
        }
        c.to_string()
            .bytes()
            .enumerate()
            .map(|(k, b)| {
                if k % 2 == 0 {
                    format!("%{b:02x}")
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect()
    }

    /// A query-string spelling: spaces as `+`.
    fn plus(c: char) -> String {
        if c == ' ' {
            "+".into()
        } else {
            c.into()
        }
    }

    /// Every character but letters and digits as a JSON `\uXXXX` escape, ASCII too.
    fn json_all(c: char) -> String {
        if c.is_ascii_alphanumeric() {
            return c.into();
        }
        let mut units = [0; 2];
        c.encode_utf16(&mut units)
            .iter()
            .map(|u| format!("\\u{u:04X}"))
            .collect()
    }

    /// Text as it appears inside a JSON string: `\` and `"` escaped.
    fn json_string(text: &str) -> String {
        text.replace('\\', r"\\").replace('"', "\\\"")
    }

    /// Text as a JSON string that is ASCII only: `\`, `"` and every other character as `\uXXXX`.
    fn json_ascii(text: &str) -> String {
        text.chars()
            .map(|c| match c {
                '\\' | '"' => format!("\\{c}"),
                c if c.is_ascii() => c.into(),
                c => json_u(c),
            })
            .collect()
    }

    /// Two layers: a JSON `\uXXXX` escape inside another JSON string (`\\u00e9`).
    fn json_json_u(c: char) -> String {
        json_string(&json_u(c))
    }

    /// POSIX quoting as Python's `shlex.quote` writes an apostrophe: `'"'"'`.
    fn shlex(c: char) -> String {
        if c == '\'' {
            r#"'"'"'"#.into()
        } else {
            c.into()
        }
    }

    /// PowerShell backtick escapes: a backtick before a space, quote, bracket or comma.
    fn ps_tick(c: char) -> String {
        if POWERSHELL_ESCAPED.contains(&c) {
            format!("`{c}")
        } else {
            c.into()
        }
    }

    /// Two layers: `shlex.quote` quoting inside a JSON string (`'\"'\"'`).
    fn json_shlex(c: char) -> String {
        json_string(&shlex(c))
    }

    /// Two layers: shell escapes inside a JSON string (`\\ `, `\\'`).
    fn json_shell(c: char) -> String {
        json_string(&shell(c))
    }

    /// Two layers: POSIX quoting inside a JSON string (`'\\''`).
    fn json_posix(c: char) -> String {
        json_string(&posix(c))
    }

    /// Two layers: percent-encoding with its `%` percent-encoded again (`%2520`).
    fn pct_pct(c: char) -> String {
        pct(c).replace('%', "%25")
    }

    /// Two layers: percent-encoding with its `%` as a JSON escape (`\u002520`).
    fn json_pct(c: char) -> String {
        pct(c).replace('%', r"\u0025")
    }

    /// An apostrophe as an escaped typographic one: JSON `\u2019`.
    fn json_curly(c: char) -> String {
        json_u(curly(c).chars().next().unwrap_or(c))
    }

    /// An apostrophe as a percent-encoded typographic one: `%E2%80%99`.
    fn pct_curly(c: char) -> String {
        pct(curly(c).chars().next().unwrap_or(c))
    }

    /// Every spelling of this computer's `home` (made of a drive or UNC or Unix root, `dirs` and
    /// `name`), each with the spelling of the name inside it.
    fn home_spellings(kind: &str, dirs: &[&str], name: &str) -> (String, Vec<(String, String)>) {
        let enc = |f: fn(char) -> String| name.chars().map(f).collect::<String>();
        let bs = dirs.join("\\");
        let fs = dirs.join("/");
        let mut out = Vec::new();
        let home = match kind {
            "drive" => {
                let home = format!("D:\\{bs}\\{name}");
                for (spelling, f) in [
                    (home.clone(), plain as fn(char) -> String),
                    (format!("D:\\\\{}\\\\{name}", dirs.join("\\\\")), plain),
                    (format!(r"D:\\\\{}\\\\{name}", dirs.join(r"\\\\")), plain),
                    (format!("d:/{fs}/{name}"), plain),
                    (format!(r"D:\/{}\/{name}", dirs.join(r"\/")), plain),
                    (format!("D%3A%5C{}%5C{}", dirs.join("%5C"), enc(pct)), pct),
                    (format!("file:///D:/{fs}/{}", enc(pct)), pct),
                    (format!("/d/{fs}/{}", enc(shell)), shell),
                    (format!("'/mnt/d/{fs}/{}'", enc(posix)), posix),
                    (format!(r"\\?\D:\{bs}\{name}"), plain),
                    (format!(r"\\HOST\d$\{bs}\{name}"), plain),
                    (format!(r"\\?\UNC\HOST\d$\{bs}\{name}"), plain),
                    (
                        format!("D:\\\\{}\\\\{}", dirs.join("\\\\"), enc(json_u)),
                        json_u,
                    ),
                    (home.to_uppercase(), upper),
                    (format!("xxD:\\{bs}\\{}", enc(curly)), curly),
                    (format!("D:\\{bs}\\{}", enc(nfd)), nfd),
                    (format!("file:///d%3a/{fs}/{}", enc(pct_mixed)), pct_mixed),
                    (format!(r"//HOST/d\$/{fs}/{}", enc(shell)), shell),
                    (format!("D:/{fs}/{}", enc(json_all)), json_all),
                    (format!("cd /d/{fs}/{}", enc(json_shell)), json_shell),
                    (format!(r"//HOST/d\\$/{fs}/{}", enc(json_shell)), json_shell),
                    (format!("file:///D:/{fs}/{}", enc(pct_pct)), pct_pct),
                    (format!("D:/{fs}/{}", enc(json_pct)), json_pct),
                    (
                        json_string(&format!(r"D:\\{}\\{}", dirs.join(r"\\"), enc(json_u))),
                        json_json_u,
                    ),
                    (
                        json_string(&format!("cd 'D:\\{bs}\\{}'", enc(shlex))),
                        json_shlex,
                    ),
                    // One layer of backslash escaping, as an unquoted shell command or Python
                    // `repr()` writes it: doubled separators, `\ `, `\'`, `\$`.
                    (
                        format!(r"cd D:\\{}\\{}", dirs.join(r"\\"), enc(shell)),
                        shell,
                    ),
                    (
                        format!(r"cd \\\\HOST\\d\$\\{}\\{}", dirs.join(r"\\"), enc(shell)),
                        shell,
                    ),
                ] {
                    out.push((spelling, f));
                }
                // Backslash paths with a second layer: percent inside JSON (with JSON's doubled
                // separators), percent twice, PowerShell backticks and `shlex.quote` quoting. A
                // name starting with `u` and four hex digits right after a single backslash would
                // read as a JSON escape, which is ambiguous, so those names skip the last three.
                out.push((
                    format!(r"D:\\{}\\{}", dirs.join(r"\\"), enc(json_pct)),
                    json_pct,
                ));
                if !name.starts_with('u') {
                    out.push((format!("D:\\{bs}\\{}", enc(pct_pct)), pct_pct));
                    out.push((format!("D:\\{bs}\\{}", enc(ps_tick)), ps_tick));
                    out.push((format!("cd 'D:\\{bs}\\{}'", enc(shlex)), shlex));
                }
                home
            }
            "unc" => {
                let home = format!(r"\\fs1\{bs}\{name}");
                for (spelling, f) in [
                    (home.clone(), plain as fn(char) -> String),
                    (format!(r"\\\\fs1\\{}\\{name}", dirs.join(r"\\")), plain),
                    (format!("//fs1/{fs}/{name}"), plain),
                    (format!(r"\\?\UNC\fs1\{bs}\{name}"), plain),
                    (format!("file://fs1/{fs}/{}", enc(pct)), pct),
                    (
                        format!(r"cd \\\\fs1\\{}\\{}", dirs.join(r"\\"), enc(shell)),
                        shell,
                    ),
                    (home.to_uppercase(), upper),
                    (
                        format!(r"\\\\fs1\\{}\\{}", dirs.join(r"\\"), enc(json_u)),
                        json_u,
                    ),
                ] {
                    out.push((spelling, f));
                }
                home
            }
            "device" => {
                // As `canonicalize` returns it on Windows; pasted without the prefix.
                let home = format!(r"\\?\D:\{bs}\{name}");
                for (spelling, f) in [
                    (format!("D:\\{bs}\\{name}"), plain as fn(char) -> String),
                    (format!("d:/{fs}/{}", enc(pct)), pct),
                    (format!("/d/{fs}/{}", enc(shell)), shell),
                ] {
                    out.push((spelling, f));
                }
                home
            }
            "private" => {
                // macOS: `/var`, `/tmp` and `/etc` are links into `/private`, and the data volume
                // is also reached under `/System/Volumes/Data`.
                let home = format!("/private/var/{fs}/{name}");
                for (spelling, f) in [
                    (format!("/var/{fs}/{name}"), plain as fn(char) -> String),
                    (format!("/private/var/{fs}/{}", enc(nfd)), nfd),
                    (
                        format!("/System/Volumes/Data/private/var/{fs}/{}", enc(pct)),
                        pct,
                    ),
                ] {
                    out.push((spelling, f));
                }
                home
            }
            "firmlink" => {
                let home = format!("/System/Volumes/Data/{fs}/{name}");
                for (spelling, f) in [
                    (format!("/{fs}/{name}"), plain as fn(char) -> String),
                    (format!("/{fs}/{}", enc(shell)), shell),
                ] {
                    out.push((spelling, f));
                }
                home
            }
            _ => {
                let home = format!("/{fs}/{name}");
                for (spelling, f) in [
                    (home.clone(), plain as fn(char) -> String),
                    (format!("/{fs}/{}", enc(shell)), shell),
                    (format!("'/{fs}/{}'", enc(posix)), posix),
                    (format!(r"\/{}\/{name}", dirs.join(r"\/")), plain),
                    (format!("%2F{}%2F{}", dirs.join("%2F"), enc(pct)), pct),
                    (format!("file:///{fs}/{}", enc(pct)), pct),
                    (format!("vscode://file/{fs}/{}", enc(pct)), pct),
                    (format!("/{fs}/{}", enc(json_u)), json_u),
                    (home.to_uppercase(), upper),
                    (format!("xx/{fs}/{}", enc(curly)), curly),
                    (format!("/{fs}/{}", enc(nfd)), nfd),
                    (format!("vscode://file?path=/{fs}/{}", enc(plus)), plus),
                    (format!("/{fs}/{}", enc(pct_mixed)), pct_mixed),
                    (format!("/{fs}/{}", enc(json_all)), json_all),
                    (format!("cd /{fs}/{}", enc(json_shell)), json_shell),
                    (format!("'/{fs}/{}'", enc(json_posix)), json_posix),
                    (format!("file:///{fs}/{}", enc(pct_pct)), pct_pct),
                    (format!("/{fs}/{}", enc(json_pct)), json_pct),
                    (format!("/{fs}/{}", enc(json_curly)), json_curly),
                    (format!("/{fs}/{}", enc(pct_curly)), pct_curly),
                    (format!("cd '/{fs}/{}'", enc(shlex)), shlex),
                    (
                        json_string(&format!("cd '/{fs}/{}'", enc(shlex))),
                        json_shlex,
                    ),
                ] {
                    out.push((spelling, f));
                }
                home
            }
        };
        let out = out
            .into_iter()
            .map(|(spelling, f)| (spelling, enc(f)))
            .collect();
        (home, out)
    }

    /// Generated names as this computer's home on a drive, a UNC share and Unix, each pasted in
    /// every escape: percent-encoding (any hex case), JSON (once and twice, `\u` for any
    /// character), `\/`, shell and POSIX quoting, `+` for spaces, NFD, device, admin-share (also
    /// with `\$`) and UNC prefixes; two layers at once (shell, POSIX or `shlex.quote` quoting
    /// inside JSON, percent inside percent or JSON, `\u` inside double JSON, escaped typographic
    /// apostrophes); `shlex.quote` quoting and PowerShell backticks on drive paths; one layer of
    /// backslash escaping (as a shell or Python `repr()` writes it) on drive and UNC paths;
    /// backslash paths needing a later round; homes holding `+`, `%20`, a typographic apostrophe
    /// or a `u` + hex word; and homes given as `\\?\...`, `/private/var/...` or
    /// `/System/Volumes/Data/...` pasted in their short form. No name token survives.
    #[test]
    fn generated_local_homes_in_every_escape_never_survive() {
        let mut generator = Gen(0x5eed_0ddb_a115_0006);
        for round in 0..10 {
            let base = generator.windows_name();
            // Every few names, a home holding a `+`, a literal `%20`, a typographic apostrophe
            // or a word that starts like a `\u` escape.
            let name = match round % 5 {
                1 => format!("{base} Kq+Zv"),
                2 => format!("{base} Kq%20Zv"),
                3 => format!("{base} Kq\u{2019}Zv"),
                4 => format!(
                    "u{:04x}{} {base}",
                    generator.below(0x10000),
                    generator.latin(1, 4)
                ),
                _ => base,
            };
            for (kind, dirs) in [
                ("drive", &["Users"][..]),
                ("drive", &["_Work", "Data"][..]),
                ("unc", &["profiles"][..]),
                ("unix", &["Users"][..]),
                ("unix", &["srv", "Data"][..]),
                ("device", &["Work"][..]),
                ("private", &["Data"][..]),
                ("firmlink", &["Users"][..]),
            ] {
                let (home, spellings) = home_spellings(kind, dirs, &name);
                let text = spellings
                    .iter()
                    .flat_map(|(spelling, _)| plain_lines("", spelling, "/"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let out = scrub_with_homes(&text, &[&home]);
                assert_no_tokens(&name, &text, &out);
                for (_, encoded) in &spellings {
                    assert_no_tokens(encoded, &text, &out);
                }
            }
        }
    }

    /// The other-user patterns are fixed; a pattern that failed to compile would never match and
    /// fail open, so each one is checked here.
    #[test]
    fn the_fixed_patterns_compile_and_match() {
        let win = ["C:", "Users", "x"].join("\\");
        assert!(home_root().is_match(&win));
        assert!(home_root().is_match(&format!("{}x", users())));
        assert!(home_root().is_match("/home/x"));
        assert!(drive_root().is_match("d%3A/x"));
    }

    /// The CPU time this thread has used: time other work on the computer takes from it does not
    /// count.
    #[cfg(unix)]
    fn thread_time() -> std::time::Duration {
        nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID)
            .expect("the thread CPU clock is readable")
            .into()
    }

    /// Elsewhere, the wall clock: the sizes' samples are the same length and take turns, so they
    /// still meet the same load.
    #[cfg(not(unix))]
    fn thread_time() -> std::time::Duration {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    }

    /// Long runs that once made the local-home search quadratic stay linear. Measured by how the
    /// time per scrub grows (4x the input must take well under the 16x a quadratic search
    /// would), never against a wall-clock limit, which a busy CI machine can miss.
    ///
    /// Each sample is timed by this thread's CPU clock, so a busy computer running other work
    /// in its place does not count. The small size is scrubbed 4 times a sample, so both sizes'
    /// samples are about as long and meet the same noise; the sizes take turns, and the
    /// fastest of five samples of each is compared.
    #[test]
    fn long_escape_runs_scrub_in_linear_time() {
        const GROWTH: u32 = 4;
        const SAMPLES: usize = 5;
        let units = [
            "\\", "%5c", "'", "/", "\\u00", "%c3", "%2525", "\\\\ ", "'\\''", "\\u0025", "` ",
            "&#39;", "\\303", "^&", "../", "(~~",
        ];
        let text_of = |unit: &str, bytes: usize| {
            [unit.repeat(bytes / unit.len()), "/home/al1".into()].concat()
        };
        // The CPU time of one scrub of `text`, averaged over `times` of them.
        let per_scrub = |text: &str, times: u32| {
            let started = thread_time();
            for _ in 0..times {
                std::hint::black_box(scrub_with_homes(text, &["/home/al"]));
            }
            (thread_time() - started) / times
        };
        for unit in units {
            let small_text = text_of(unit, 64 * 1024);
            let large_text = text_of(unit, 64 * 1024 * GROWTH as usize);
            // An untimed scrub of each warms caches and lazy statics.
            let _ = per_scrub(&small_text, 1);
            let _ = per_scrub(&large_text, 1);
            let (mut small, mut large) = (std::time::Duration::MAX, std::time::Duration::MAX);
            for _ in 0..SAMPLES {
                small = small.min(per_scrub(&small_text, GROWTH));
                large = large.min(per_scrub(&large_text, 1));
            }
            assert!(
                large < small * 8 + std::time::Duration::from_millis(50),
                "{unit:?}: 64 KiB took {small:?} a scrub, 256 KiB took {large:?} \
                 (CPU time, fastest of {SAMPLES})"
            );
            // `/home/al1` is not this computer's home (`/home/al`); after a quote it is another
            // user's, so it may go, but nothing before it changes.
            let out = scrub_with_homes(&large_text, &["/home/al"]);
            assert!(
                out.starts_with(&large_text[..256 * 1024 - unit.len()]),
                "{unit:?}"
            );
        }
    }

    /// A home reached through a symbolic link is found under its real path too.
    #[cfg(unix)]
    #[test]
    fn a_linked_home_is_found_under_its_real_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        let real = dir.path().join("qzx home");
        std::fs::create_dir(&real).expect("real dir");
        let link = dir.path().join("lnk");
        std::os::unix::fs::symlink(&real, &link).expect("link");
        let home = link.to_string_lossy().into_owned();
        let resolved = std::fs::canonicalize(&real).expect("canonical");
        for path in [real.clone(), resolved] {
            let text = format!("see {}/proj", path.display());
            let out = scrub_with_homes(&text, &[&home]);
            assert!(!out.contains("qzx"), "{text} -> {out}");
        }
    }

    #[test]
    fn only_apostrophes_keep_an_unclosed_name_whole() {
        let home = ["C:", "Users", "alice"].join("\\");
        assert_eq!(scrub(&format!("`{home}` src/main.rs")), "`~` src/main.rs");
        assert_eq!(
            scrub(&format!("\u{201C}{home}\u{201D} src/main.rs")),
            "\u{201C}~\u{201D} src/main.rs"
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

    /// `text` with `{U}` spelled `Users`, so no literal home path sits in the source (CI rejects
    /// one).
    fn u(text: &str) -> String {
        text.replace("{U}", "Users")
    }

    /// Every form of another user's home listed in #149 (by item number), with no local home set:
    /// each loses the user name, and the rest of the path keeps its shape.
    #[test]
    fn other_users_homes_in_every_form_from_issue_149_lose_the_name() {
        let cases: &[(u32, &str, &str)] = &[
            (1, r#"~~/{U}/bob/proj~~"#, r#"~~~/proj~~"#),
            (1, r#"__/{U}/bob/proj__"#, r#"__~/proj__"#),
            (1, r#"~~C:\{U}\bob\proj~~"#, r#"~~~\proj~~"#),
            (1, r#"__C:\{U}\bob\proj__"#, r#"__~\proj__"#),
            (2, r#"/cygdrive/c/{U}/bob/proj"#, r#"~/proj"#),
            (3, r#"/System/Volumes/Data/{U}/bob/proj"#, r#"~/proj"#),
            (4, r#"/var/home/bob/proj"#, r#"~/proj"#),
            (4, r#"/export/home/bob/proj"#, r#"~/proj"#),
            (5, r#"/mnt/wsl/c/{U}/bob/proj"#, r#"~/proj"#),
            (6, r#"vscode://file/{U}/bob/proj"#, r#"vscode://file~/proj"#),
            (
                6,
                r#"cursor://file/home/bob/proj"#,
                r#"cursor://file~/proj"#,
            ),
            (
                6,
                r#"vscode://file/c:/{U}/bob/proj"#,
                r#"vscode://file/~/proj"#,
            ),
            (
                7,
                r#"file://myhost/home/bob/proj"#,
                r#"file://myhost~/proj"#,
            ),
            (
                8,
                r#"ssh://deploy@host/home/bob/proj"#,
                r#"ssh://deploy@host~/proj"#,
            ),
            (
                8,
                r#"sftp://deploy@host/home/bob/proj"#,
                r#"sftp://deploy@host~/proj"#,
            ),
            (9, r#"C%3A%5C{U}%5Cbob%5Cproj"#, r#"~%5Cproj"#),
            (10, r#"C:\\\\{U}\\\\bob\\\\proj"#, r#"~\\\\proj"#),
            (11, r#"\/{U}\/bob\/proj"#, r#"~\/proj"#),
            (12, r#"cd "/{U}/John Doe/proj""#, r#"cd "~/proj""#),
            (12, r#"cd /{U}/John\ Doe/proj"#, r#"cd ~/proj"#),
            (13, r#"cd /home/o\'brien/proj"#, r#"cd ~/proj"#),
            (13, r#"cd '/{U}/O'\''Brien/proj'"#, r#"cd '~/proj'"#),
            (14, r#"'C:\{U}\James' Office' and more"#, r#"'~' and more"#),
            (15, r#"(C:\{U}\1) Bob\proj)"#, r#"(~\proj)"#),
            (17, r#"C:\Documents and Settings\bob\proj"#, r#"~\proj"#),
            (18, r#"\\server\share\sub\{U}\bob\proj"#, r#"~\proj"#),
            (19, r#"+++/{U}/bob/proj"#, r#"+++~/proj"#),
            (19, "ok\n---/home/bob/proj", "ok\n---~/proj"),
            (20, r#"(~~/{U}/alice/proj~~)"#, r#"(~~~/proj~~)"#),
            (20, r#"(__/{U}/alice/proj__)"#, r#"(__~/proj__)"#),
            (20, r#"[~~/{U}/alice/proj~~]"#, r#"[~~~/proj~~]"#),
            (20, r#"**_/{U}/alice/proj_**"#, r#"**_~/proj_**"#),
            (21, r#"C%3a%2f{U}%2fbob%2fproj"#, r#"~%2fproj"#),
            (22, r#"'C:\{U}\O'\''Brien\proj'"#, r#"'~\proj'"#),
            (23, r#"/mnt/c/{U}/John\ Doe/proj"#, r#"~/proj"#),
            (24, r#"'C:\{U}\James' Big Office\proj"#, r#"'~\proj"#),
            (25, r#"C:\\{U}\\John\u0020Doe\\proj"#, r#"~\\proj"#),
            (26, r#"/private/{U}/bob/proj"#, r#"~/proj"#),
            (26, r#"/Volumes/Macintosh HD/{U}/bob/proj"#, r#"~/proj"#),
            (27, r#"../{U}/bob/proj"#, r#"..~/proj"#),
            (27, r#"~/../../{U}/bob/proj"#, r#"~/../..~/proj"#),
            (28, r#"zed://file/{U}/bob/proj"#, r#"zed://file~/proj"#),
            (
                28,
                r#"windsurf://file/{U}/bob/proj"#,
                r#"windsurf://file~/proj"#,
            ),
            (29, r#"//HOST/c\$/{U}/bob/proj"#, r#"~/proj"#),
            (
                30,
                r#"{"cmd":"cd /{U}/John\\ Doe/proj"}"#,
                r#"{"cmd":"cd ~/proj"}"#,
            ),
            (
                30,
                r#"{"cmd":"cd /{U}/O\\'Brien/proj"}"#,
                r#"{"cmd":"cd ~/proj"}"#,
            ),
            (
                30,
                r#"{"cmd":"cd '/{U}/O'\\''Brien/proj'"}"#,
                r#"{"cmd":"cd '~/proj'"}"#,
            ),
            (33, r#"\\wsl$\Ubuntu\home\bob\proj"#, r#"~\proj"#),
            (33, r#"\\wsl.localhost\Ubuntu\home\bob\proj"#, r#"~\proj"#),
            (34, r#"cd '/{U}/O'"'"'Brien/proj'"#, r#"cd '~/proj'"#),
            (34, r#"cd 'C:\{U}\O'"'"'Brien\proj'"#, r#"cd '~\proj'"#),
            (
                34,
                r#"{"cmd":"cd '/{U}/O'\"'\"'Brien/proj'"}"#,
                r#"{"cmd":"cd '~/proj'"}"#,
            ),
            (35, r#"C%253A%255C{U}%255Cbob%255Cproj"#, r#"~%255Cproj"#),
            (36, r#"cd /{U}/John` Doe/proj"#, r#"cd ~/proj"#),
            (36, r#"cd /home/o`'brien/proj"#, r#"cd ~/proj"#),
            (37, r#"%2F{U}%2Fbob%2Fproj"#, r#"~%2Fproj"#),
            (37, r#"%2Fhome%2Fbob%2Fproj"#, r#"~%2Fproj"#),
            (38, r#"'C:\\{U}\\O\'Brien\\proj'"#, r#"'~\\proj'"#),
            (39, r#"cd C:\\{U}\\John\ Doe\\proj"#, r#"cd ~\\proj"#),
            (
                39,
                r#"cd \\\\HOST\\c\$\\{U}\\John\ Doe\\proj"#,
                r#"cd ~\\proj"#,
            ),
            (40, r#"C:\{U}\O&#39;Brien\proj"#, r#"~\proj"#),
            (41, r#"C:\\\\{U}\\\\alice\\\\proj"#, r#"~\\\\proj"#),
            (42, r#"/{U}/Jos\u00e9/proj"#, r#"~/proj"#),
            (42, r#"/home/Jos\u00e9/proj"#, r#"~/proj"#),
            (43, r#"/{U}/john\_doe/proj"#, r#"~/proj"#),
            (44, r#""/{U}/Jos\303\251/proj""#, r#""~/proj""#),
            (44, r#"$'/{U}/Jos\xc3\xa9/proj'"#, r#"$'~/proj'"#),
            (45, r#"/{U}/O&#39;Brien/proj"#, r#"~/proj"#),
        ];
        for &(item, text, want) in cases {
            let text = u(text);
            assert_eq!(scrub(&text), u(want), "#149 item {item}: {text}");
        }
    }

    /// #149 item 16, kept on purpose: a bare `/home/<x>.<ext>` with a known source extension is a
    /// file such as `/home/hero.tsx` far more often than a user called `jo.md`, so it stays. It
    /// goes as soon as anything shows it is a folder (a path below it) or a home (`file:`).
    #[test]
    fn a_bare_home_named_like_a_source_file_stays_on_purpose() {
        for text in ["see /home/jo.md", "see /home/JO.MD", "see /home/hero.tsx"] {
            assert_eq!(scrub(text), text);
        }
        assert_eq!(scrub("see /home/jo.md/proj"), "see ~/proj");
        assert_eq!(scrub("see file:///home/jo.md"), "see file://~");
    }

    /// The forms #149 fixes never touch text that names no home: routes, addresses, diffs,
    /// Markdown, escapes and entities on their own, other roots.
    #[test]
    fn new_forms_leave_text_without_a_home_alone() {
        for text in [
            "GET /users/me and /api/home/feed",
            "see https://example.test/a/../{U}/guide and https://example.test/file/{U}/x",
            "src/../{U}/x and a/../home/x",
            "ssh://deploy@host/srv/app and vscode://settings/editor",
            "100% done, a & b, x^2, don't, $'abc', `code` here",
            "+++ b/src/main.rs\n--- a/src/main.rs",
            "__init__.py and ~~struck~~ and **bold** and (_x_)",
            "/Volumes/Backup/projects/x and /export/data/x and /var/log/syslog",
            r#""src/caf\303\251.rs" and $'caf\xc3\xa9'"#,
            r"C:\Work\123\x and C:\Work\201\y and C:\Work\.cargo",
            "see %2Fetc%2Fhosts and &amp; and &#39; and ^& and `` and \\_x",
            r"\\server\share\docs\x and \\wsl$\Ubuntu\srv\x",
        ] {
            let text = u(text);
            assert_eq!(scrub(&text), text);
        }
        // A Markdown code span still closes the path, though a backtick before a space is also a
        // PowerShell escape.
        assert_eq!(scrub("`/home/alice` src/main.rs"), "`~` src/main.rs");
        assert_eq!(scrub("`/home/alice` and more"), "`~` and more");
        // A quoted Unix name runs through spaces only while its quote is open.
        assert_eq!(
            scrub(r#""/home/alice" and "/tmp/x y/z""#),
            r#""~" and "/tmp/x y/z""#
        );
        assert_eq!(scrub("cd /home/alice and/or more"), "cd ~ and/or more");
        // A Windows folder after a shell-style `\.` is a separate folder, not part of the name.
        let cargo = ["C:", "Users", "John Doe", ".cargo", "bin"].join("\\");
        assert_eq!(scrub(&format!("bin {cargo}")), r"bin ~\.cargo\bin");
    }

    /// Valid JSON holding other users' homes in the #149 forms stays valid JSON, without names.
    #[test]
    fn json_holding_new_forms_stays_valid() {
        let value = serde_json::json!({
            "cmd": u("cd /{U}/John\\ Doe/proj && cd '/{U}/O'\\''Brien/x'"),
            "win": u("C:\\{U}\\O'Brien\\proj"),
            "unc": u("\\\\wsl$\\Ubuntu\\home\\bob\\x"),
            "url": u("vscode://file/{U}/Zoe Smith/x?line=3"),
            "md": u("(~~/{U}/alice/x~~)"),
        });
        for text in [
            value.to_string(),
            serde_json::to_string(&value.to_string()).unwrap(),
        ] {
            let out = scrub(&text);
            serde_json::from_str::<serde_json::Value>(&out).expect("still valid JSON");
            for name in ["John", "Brien", "bob", "Zoe", "alice"] {
                assert!(!out.contains(name), "{name} in {out}");
            }
        }
    }

    /// This computer's own home in the rare spellings #149 tracks (items 31, 32, 46 to 48).
    #[test]
    fn local_homes_in_every_form_from_issue_149_are_removed() {
        let cases: &[(u32, &str, &str, &str)] = &[
            (
                31,
                "/srv/people/a%20b",
                "file:///srv/people/a%2520b/proj",
                "file://~/proj",
            ),
            (
                31,
                "/srv/people/a%20b",
                r"cd /srv/people/a\%20b/proj",
                "cd ~/proj",
            ),
            (
                31,
                "/srv/people/a%20b",
                r#""/srv/people/a\u002520b/proj""#,
                r#""~/proj""#,
            ),
            (
                32,
                r"C:\{U}\ubbe1234 O'Brien",
                r"C:\\{U}\\ubbe1234 O\u0027Brien\\proj",
                r"~\\proj",
            ),
            (
                32,
                r"C:\{U}\u1234 Doe",
                r"C:\\{U}\\u1234\u0020Doe\\proj",
                r"~\\proj",
            ),
            (
                32,
                r"D:\Work\ubbe1234 José",
                r"D:\\Work\\ubbe1234 Jos\u00e9\\proj",
                r"~\\proj",
            ),
            (
                47,
                r"D:\_work\O'Brien Doe",
                r"'D:\\_work\\O\'Brien%252520Doe\\proj'",
                r"'~\\proj'",
            ),
            (
                48,
                r"D:\Work\Bob & Alice",
                r"D:\Work\Bob &amp; Alice\proj",
                r"~\proj",
            ),
            (
                48,
                r"D:\Work\Bob & Alice",
                r"D:\Work\Bob ^& Alice\proj",
                r"~\proj",
            ),
            (48, r"D:\Work\José", r"D:\Work\Jos\xc3\xa9\proj", r"~\proj"),
            (
                48,
                r"D:\Work\José",
                r#""D:\\Work\\Jos\303\251\\proj""#,
                r#""~\\proj""#,
            ),
            (
                48,
                r"D:\Work\John Doe",
                "file:///D|/Work/John%20Doe/proj",
                "file:///~/proj",
            ),
        ];
        for &(item, home, text, want) in cases {
            let (home, text) = (u(home), u(text));
            assert_eq!(
                scrub_with_homes(&text, &[&home]),
                u(want),
                "#149 item {item}: {text} for {home}"
            );
        }
        // Item 46: seven layers of JSON string escaping (one past the old six-round limit).
        let home = ["D:", "Work", "Zed Quill"].join("\\");
        let mut text = format!("\"{home}\\proj\"");
        for _ in 0..7 {
            text = json_string(&text);
        }
        let out = scrub_with_homes(&format!("{{\"v\":\"{text}\"}}"), &[&home]);
        assert!(!out.contains("Zed") && !out.contains("Quill"), "{out}");
        serde_json::from_str::<serde_json::Value>(&out).expect("still valid JSON");
    }

    /// The new roots and path starts of #149 with generated names: no name token survives.
    #[test]
    fn generated_names_never_survive_under_the_new_roots() {
        let mut generator = Gen(0x0149_0149_5eed_0001);
        let windows: Vec<(String, &str)> = [
            ("/cygdrive/c/{U}/", "/"),
            ("/mnt/wsl/c/{U}/", "/"),
            (r"C:\Documents and Settings\", "\\"),
            (r"\\s1\share\sub\{U}\", "\\"),
            ("vscode://file/c:/{U}/", "/"),
            ("file:///C|/{U}/", "/"),
        ]
        .into_iter()
        .map(|(root, sep)| (u(root), sep))
        .collect();
        let unix: Vec<(String, &str)> = [
            ("/var/home/", "/"),
            ("/export/home/", "/"),
            ("/System/Volumes/Data/{U}/", "/"),
            ("/private/{U}/", "/"),
            ("/Volumes/Macintosh HD/{U}/", "/"),
            (r"\\wsl$\Ubuntu\home\", "\\"),
            ("vscode://file/{U}/", "/"),
            ("cursor://file/home/", "/"),
            ("ssh://deploy@host/home/", "/"),
            ("file://myhost/{U}/", "/"),
            ("../{U}/", "/"),
        ]
        .into_iter()
        .map(|(root, sep)| (u(root), sep))
        .collect();
        for _ in 0..40 {
            let name = generator.windows_name();
            for (root, sep) in &windows {
                let text = lines(root, &name, sep);
                assert_no_tokens(&name, &text, &scrub(&text));
            }
            let name = generator.unix_name();
            for (root, sep) in &unix {
                let text = lines(root, &name, sep);
                assert_no_tokens(&name, &text, &scrub(&text));
            }
        }
    }

    /// A Unix name with spaces, written in every escape #149 lists, loses every word.
    #[test]
    fn unix_names_with_spaces_in_every_escape_lose_every_word() {
        let root = u("/{U}/");
        for name in ["Zoe Quill", "Zoe O'Quill"] {
            let spellings = [
                format!("cd \"{root}{name}/proj\""),
                format!("cd '{root}{}/proj'", name.replace('\'', r"'\''")),
                format!("cd '{root}{}/proj'", name.replace('\'', r#"'"'"'"#)),
                format!(
                    "cd {root}{}/proj",
                    name.replace(' ', r"\ ").replace('\'', r"\'")
                ),
                format!(
                    "cd {root}{}/proj",
                    name.replace(' ', "` ").replace('\'', "`'")
                ),
                format!(
                    "{root}{}/proj",
                    name.replace(' ', "%20").replace('\'', "%27")
                ),
                format!(
                    "{root}{}/proj",
                    name.replace(' ', r"\u0020").replace('\'', "&#39;")
                ),
            ];
            for text in spellings {
                let out = scrub(&text);
                assert!(
                    !out.contains("Zoe") && !out.contains("Quill"),
                    "{text} -> {out}"
                );
                assert!(
                    out.ends_with("~/proj")
                        || out.ends_with("~/proj\"")
                        || out.ends_with("~/proj'"),
                    "{text} -> {out}"
                );
            }
        }
    }

    /// Review of #149: a Markdown code span closing before punctuation, or with a run of
    /// backticks, ends the path; a PowerShell backtick escape never swallows the prose after it.
    #[test]
    fn code_spans_closing_before_punctuation_end_the_path() {
        for (text, want) in [
            (r"see (`C:\{U}\alice`) and more", r"see (`~`) and more"),
            (r"see `C:\{U}\alice`, and more", r"see `~`, and more"),
            (
                r#"{"msg": "(`C:\\{U}\\alice`) and more"}"#,
                r#"{"msg": "(`~`) and more"}"#,
            ),
            ("``/home/alice`` src/main.rs", "``~`` src/main.rs"),
            ("``/home/alice``, src/main.rs", "``~``, src/main.rs"),
            ("see (`/home/alice`) and more", "see (`~`) and more"),
        ] {
            assert_eq!(scrub(&u(text)), u(want), "{text}");
        }
        let json = u(r#"{"msg": "(`C:\\{U}\\alice`) and more"}"#);
        serde_json::from_str::<serde_json::Value>(&scrub(&json)).expect("still valid JSON");
        // A PowerShell escape outside any code span is still read.
        assert_eq!(scrub(&u("cd /{U}/John` Doe/proj")), "cd ~/proj");
    }

    /// Review of #149: a disk name never starts or ends with a space, so a `/Volumes/<disk>`
    /// argument and a separate home path stay two paths.
    #[test]
    fn a_volume_argument_and_a_separate_home_stay_two_paths() {
        assert_eq!(
            scrub(&u("cp /Volumes/Backup /{U}/bob/proj")),
            "cp /Volumes/Backup ~/proj"
        );
        assert_eq!(
            scrub(&u("ls /Volumes/Disk && cd /{U}/bob/proj")),
            "ls /Volumes/Disk && cd ~/proj"
        );
        assert_eq!(scrub(&u("/Volumes/Macintosh HD/{U}/bob/proj")), "~/proj");
        assert_eq!(scrub(&u("/Volumes/Macintosh%20HD/{U}/bob/proj")), "~/proj");
    }

    /// Review of #149: `Documents and Settings` with its spaces escaped (item 17).
    #[test]
    fn escaped_documents_and_settings_lose_the_name() {
        for (text, want) in [
            (
                "file:///C:/Documents%20and%20Settings/bob/proj",
                "file:///~/proj",
            ),
            ("C%3A%5CDocuments%20and%20Settings%5Cbob%5Cproj", "~%5Cproj"),
            (
                r"C:\\Documents\u0020and\u0020Settings\\bob\\proj",
                r"~\\proj",
            ),
            (r"cd C:\\Documents\ and\ Settings\\bob\\proj", r"cd ~\\proj"),
        ] {
            assert_eq!(scrub(text), want, "{text}");
        }
    }

    /// Review of #149 cleanups: an empty quoted name, a web host called `file`, and a WSL share
    /// in logs.
    #[test]
    fn review_cleanups_of_issue_149() {
        let text = u(r#""/{U}/ foo/bar""#);
        assert_eq!(scrub(&text), text);
        for text in ["https://file/home/hero.tsx", "see http://file/home/alice"] {
            assert_eq!(scrub(text), text);
        }
        let share = r"\\wsl$\Ubuntu\home\bob";
        assert_eq!(Homes::new(&[]).scrub(share, Rules::Logs), "~");
        assert_eq!(scrub(r"\\wsl$\Ubuntu\home\jo.md"), "~");
    }
}
