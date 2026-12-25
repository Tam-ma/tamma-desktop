//! Secret scrubbing and byte budgets for diagnostics.
//!
//! Applied to every structured log line (and any diagnostic payload) **before** it is
//! serialized to disk: well-known credential shapes and the values of sensitive JSON keys are
//! replaced with `[REDACTED]`, and the result is clipped to a byte budget on a UTF-8 boundary.
//!
//! The patterns below are deliberately written so the source never contains a literal
//! credential prefix (the public-repo guard greps for those).

use std::borrow::Cow;
use std::sync::OnceLock;

use regex::Regex;

/// Replacement marker for scrubbed secrets.
pub const REDACTED: &str = "[REDACTED]";

/// Default per-line diagnostic budget: 64 KiB.
pub const DEFAULT_LOG_BUDGET: usize = 64 * 1024;

const TRUNCATION_MARKER: &str = "…[truncated]";

/// Credential-shaped token patterns, as source. Every one must compile: [`token_patterns`]
/// panics rather than silently dropping a pattern (which would leak that credential shape).
const TOKEN_PATTERNS: &[&str] = &[
    r"tamma_agent_[0-9a-f]{64}",
    r"tamma_turn_[0-9a-f]{64}",
    // `sk-` keys are matched by [`redact_sk_keys`], which needs more than a pattern.
    // Stripe secret and restricted keys (`sk_live_...`, `rk_test_...`).
    r"\b[rs]k_(?:live|test)_[A-Za-z0-9]{16,}",
    // GitHub tokens (classic, OAuth, user/server, refresh) and fine-grained PATs.
    r"gh[pousr]_[A-Za-z0-9]{20,}",
    r"github_pat_[A-Za-z0-9_]{20,}",
    // Linear API keys.
    r"lin[_]api[_][A-Za-z0-9]{16,}",
    // Slack tokens.
    r"xox[abprs]-[A-Za-z0-9\-]{10,}",
    // AWS access key ids.
    r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b",
    // Google API keys.
    r"\bAIza[0-9A-Za-z_\-]{35}\b",
    // JWTs.
    r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
    // PEM private key blocks.
    r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
];

fn token_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| TOKEN_PATTERNS.iter().map(|p| compile(p)).collect())
}

fn bearer_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile(r"(?i)\b(bearer|basic|token)\s+[A-Za-z0-9._~+/\-]{8,}=*"))
}

fn url_userinfo_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Matches URL credentials `scheme://user[:pass]@host` while skipping `@` in paths,
    // queries, or fragments (e.g., `https://unpkg.com/@scope/pkg`, `https://host?a=x@y`).
    RE.get_or_init(|| compile(r#"([a-zA-Z][a-zA-Z0-9+.-]*://)([^\s/@?#"'<>]+)@"#))
}

/// Returns whether a field/key name matches the sensitive credential key pattern.
pub fn is_sensitive_key(key: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        compile(
            r"(?i)(?:password|passwd|secret|token|api[_\-]?key|authorization|cookie|credential|private[_\-]?key)",
        )
    });
    re.is_match(key)
}

fn quoted_sensitive_assignment_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Matches shell-quoted whole `KEY=VALUE` tokens such as
        // `env 'API_TOKEN=sample private value' npm test`,
        // `env $'API_TOKEN=sample\' private value' npm test`, `export 'API_TOKEN=a b'`, or
        // `export "DB_PASSWORD=a b"` where the opening quote precedes the variable name.
        compile(
            r#"(?i)(\$')([a-z0-9_\-]*(?:password|passwd|secret|token|api[_\-]?key|authorization|cookie|credential|private[_\-]?key)[a-z0-9_\-]*=)(?:[^'\\]|\\[\s\S])*(')|(')([a-z0-9_\-]*(?:password|passwd|secret|token|api[_\-]?key|authorization|cookie|credential|private[_\-]?key)[a-z0-9_\-]*=)[^']*(?:'\\''[^']*)*(')|(")([a-z0-9_\-]*(?:password|passwd|secret|token|api[_\-]?key|authorization|cookie|credential|private[_\-]?key)[a-z0-9_\-]*=)(?:[^"\\]|\\[\s\S])*(")"#,
        )
    })
}

fn sensitive_key_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // "key": "value" (JSON) and key=value (logfmt / env / shell, URL queries) for sensitive
        // key names, and `inv` (a pairing invitation token in a `tamma://pair` link). JSON log
        // lines escape inner quotes, so match `\"...\"`, `"..."`, ANSI-C `$'...'` (honoring
        // backslash escapes such as `\'`), shell single-quoted `'...'` (with `'\''` escapes),
        // and unquoted tokens (including `\ `-escaped spaces).
        // Exclude `{`, `[`, `]` from the unquoted value branch so structured JSON containers
        // are left intact for inner-field scrubbing.
        compile(
            r#"(?i)((?:\\?")?(?:[a-z0-9_\-]*(?:password|passwd|secret|token|api[_\-]?key|authorization|cookie|credential|private[_\-]?key)[a-z0-9_\-]*|\binv)(?:\\?")?\s*[:=]\s*)(\\"(?:[^"\\]|\\[^"])*\\"|"(?:[^"\\]|\\[\s\S])*"|\$'(?:[^'\\]|\\[\s\S])*'|'[^']*(?:'\\''[^']*)*'|(?:\\ |[^\s,}&{\[\]])+)"#,
        )
    })
}

/// Scrubs credential-shaped substrings and sensitive key values.
pub fn redact(input: &str) -> String {
    // URL userinfo (`https://user:pass@host`) and header-style credentials first, so the
    // key/value pass below cannot split them.
    let mut out = url_userinfo_pattern()
        .replace_all(input, |caps: &regex::Captures<'_>| {
            format!("{}{REDACTED}@", &caps[1])
        })
        .into_owned();
    out = bearer_pattern()
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            format!("{} {REDACTED}", &caps[1])
        })
        .into_owned();
    out = quoted_sensitive_assignment_pattern()
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            if let (Some(open), Some(key_eq), Some(close)) = (caps.get(1), caps.get(2), caps.get(3))
            {
                format!(
                    "{}{}{REDACTED}{}",
                    open.as_str(),
                    key_eq.as_str(),
                    close.as_str()
                )
            } else if let (Some(open), Some(key_eq), Some(close)) =
                (caps.get(4), caps.get(5), caps.get(6))
            {
                format!(
                    "{}{}{REDACTED}{}",
                    open.as_str(),
                    key_eq.as_str(),
                    close.as_str()
                )
            } else {
                format!("{}{}{REDACTED}{}", &caps[7], &caps[8], &caps[9])
            }
        })
        .into_owned();
    out = sensitive_key_pattern()
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let prefix = &caps[1];
            let value = &caps[2];
            if value.starts_with("$'") {
                return format!("{prefix}$'{REDACTED}'");
            }
            let quote = if value.starts_with("\\\"") {
                "\\\""
            } else if value.starts_with('"') {
                "\""
            } else if value.starts_with('\'') {
                "'"
            } else {
                // Keep JSON valid when replacing an unquoted scalar (number/bool/null)
                // under a quoted JSON key by emitting a quoted string `"[REDACTED]"`.
                match prefix.trim_end().strip_suffix(':') {
                    Some(key_part) if key_part.trim_end().ends_with("\\\"") => "\\\"",
                    Some(key_part) if key_part.trim_end().ends_with('"') => "\"",
                    _ => "",
                }
            };
            format!("{prefix}{quote}{REDACTED}{quote}")
        })
        .into_owned();
    out = redact_sk_keys(&out, false);
    for re in token_patterns() {
        out = re.replace_all(&out, REDACTED).into_owned();
    }
    out
}

/// Scopes after `sk-` used by Anthropic and OpenAI project, service account and admin keys.
const SK_SCOPES: &[&str] = &["ant-", "proj-", "svcacct-", "admin-"];

/// Shortest key body that [`redact`] and [`redact_known_tokens`] treat as an `sk-` key.
const SK_MIN_BODY: usize = 16;

/// How far past an `sk-` prefix the key rule looks. A longer run is taken as a key (failing
/// closed), so a long `sk-a-sk-a-...` run is checked in linear time.
const SK_SCAN_CAP: usize = 256;

/// Byte length of the `[A-Za-z0-9_-]` run at the start of `bytes`. Every counted byte is ASCII,
/// so the length is always a character boundary of the text the bytes came from.
fn key_run_len(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        .count()
}

/// Splits what follows an `sk-` / `sk_` prefix into `(scope length, key body length)`.
///
/// The body is the whole run of `[A-Za-z0-9_-]` after any known scope, so random keys whose
/// base64url body holds dashes (`sk-Ab3x-9KqZ...`, `sk-or-v1-...`, `sk-None-...`) count in full and a
/// check fails closed. The one exception is a name made only of lowercase words joined by dashes
/// (`adapter-cloudflare`, `loading-skeleton`): only its first word counts, exactly as if the
/// dash ended it, so such names are not taken for keys.
fn sk_parts(after_prefix: &str) -> (usize, usize) {
    let scope = SK_SCOPES
        .iter()
        .find(|s| after_prefix.starts_with(**s))
        .map_or(0, |s| s.len());
    let body = &after_prefix[scope..];
    // Cap the scan on bytes: slicing the text at a byte count could split a character.
    let capped = &body.as_bytes()[..body.len().min(SK_SCAN_CAP + 1)];
    let run = &body[..key_run_len(capped)];
    if run.len() > SK_SCAN_CAP {
        return (scope, run.len());
    }
    let lowercase_words = run.contains('-')
        && run
            .split('-')
            .all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_lowercase()));
    let len = if lowercase_words {
        run.split('-').next().map_or(0, str::len)
    } else {
        run.len()
    };
    (scope, len)
}

/// Length of the key body after an `sk-` / `sk_` prefix (and any known scope), by the rule in
/// [`sk_parts`]. Pass the text in its original case: case tells a key from a kebab-case name.
/// Shared with the activity feed's secret check, so both agree on what a key is.
pub fn sk_key_tail(after_prefix: &str) -> usize {
    sk_parts(after_prefix).1
}

/// Replaces `sk-` keys with [`REDACTED`]. Never matches mid-identifier after an alphanumeric
/// character (so `task-<uuid>` and `disk-<id>` are preserved). With `word_start`, also skips
/// matches preceded by `_` or `-`.
fn redact_sk_keys(input: &str, word_start: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last = 0;
    for (at, prefix) in input.match_indices("sk-") {
        if at < last {
            continue;
        }
        let prev = input[..at].chars().next_back();
        if prev.is_some_and(|c| c.is_alphanumeric() || (word_start && matches!(c, '_' | '-'))) {
            continue;
        }
        let after = &input[at + prefix.len()..];
        let (scope, mut body) = sk_parts(after);
        if body < SK_MIN_BODY {
            continue;
        }
        if body > SK_SCAN_CAP {
            // Past the scan cap: the whole run goes, once.
            body = key_run_len(&after.as_bytes()[scope..]);
        }
        out.push_str(&input[last..at]);
        out.push_str(REDACTED);
        last = at + prefix.len() + scope + body;
    }
    out.push_str(&input[last..]);
    out
}

/// Whether `input` holds a well-known credential shape anywhere, including after a `_` or `-`
/// (`thr-<token>`, `thr_sk_live_…`) or a percent-encoded separator (`a%2F<token>`), which
/// [`redact_known_tokens`] leaves alone because a credential there does not start a word. A
/// shape that needs a word start still needs one not glued to a letter or digit, so
/// `network_test_…` is never read as a key. For names, not prose. One pass of a regex set
/// (linear time) over the name and its percent-decoding, plus the `sk-` scan.
///
/// Known gap: a token glued to a letter or digit (`x<AKIA…>`, `v1<JWT>`, `ab<sk_live_…>`,
/// `ab<sk-…>`) is not seen, the price of never reading an ordinary word as a key.
pub fn contains_known_token(input: &str) -> bool {
    static SET: OnceLock<regex::RegexSet> = OnceLock::new();
    let set = SET.get_or_init(|| {
        let after_separator: Vec<String> = token_patterns()
            .iter()
            .map(|re| {
                let p = re.as_str();
                let p = p
                    .strip_prefix(r"\b")
                    .map_or_else(|| p.to_owned(), |rest| format!("(?:^|[^A-Za-z0-9]){rest}"));
                p.replace(r"\b", "")
            })
            .collect();
        regex::RegexSet::new(after_separator).expect("redaction patterns are valid literals")
    });
    let found = |text: &str| set.is_match(text) || redact_sk_keys(text, false) != text;
    found(input) || (input.contains('%') && found(&percent_decoded(input)))
}

/// `input` with each `%XX` escape read as its byte (lossy UTF-8); other text as it is.
fn percent_decoded(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Scrubs only well-known credential shapes (provider keys, forge tokens, JWTs, PEM private
/// keys). Unlike [`redact`] it leaves `token ...` / `password: ...` wording alone, so it is safe for
/// prose a person wrote, where those words are ordinary English.
pub fn redact_known_tokens(input: &str) -> String {
    let mut out = redact_sk_keys(input, true);
    for re in token_patterns() {
        let mut next = String::with_capacity(out.len());
        let mut last = 0;
        for m in re.find_iter(&out) {
            // A credential starts a word: `disk-usage-monitoring` must not lose its `sk-...` tail.
            let joined = out[..m.start()]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-'));
            if joined {
                continue;
            }
            next.push_str(&out[last..m.start()]);
            next.push_str(REDACTED);
            last = m.end();
        }
        next.push_str(&out[last..]);
        out = next;
    }
    out
}

/// Replacement for an email address in [`redact_personal`] and [`redact_contacts`].
pub const EMAIL_REDACTED: &str = "[EMAIL]";

/// Replacement for a home folder: see [`crate::homes`].
pub const HOME_REDACTED: &str = crate::homes::HOME;

/// Replacement for this computer's account name outside a path.
pub const USER_REDACTED: &str = "[USER]";

/// Compiles one of this module's fixed patterns. Every caller passes a literal, so this cannot
/// fail at run time; if a pattern were ever broken it panics (and every redaction test with it)
/// rather than falling back to a pattern that matches nothing and silently stops redacting.
fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("redaction patterns are valid literals")
}

/// An email address: a plain (Unicode) or quoted local part, `@` or its URL encoding `%40`, and
/// a dotted domain ending in a letter TLD or a punycode (`xn--`) one. Group 1 is the domain.
fn email_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        compile(
            r#"(?:\\?"[^"\\\r\n:,{}]{1,64}\\?"|[\p{L}\p{N}\p{M}._%+\-]+)(?:@|%40)((?:[\p{L}\p{N}](?:[\p{L}\p{N}\-]{0,61}[\p{L}\p{N}])?\.)+(?:(?i:xn--[a-z0-9\-]{1,59})|\p{L}{2,63}))"#,
        )
    })
}

/// File and unit-name endings that follow `@` in names that are not addresses: asset scales
/// (`icon@2x.png`, `logo@dark.svg`) and systemd template units (`tammad@user.service`).
const NOT_A_TLD: &[&str] = &[
    "png",
    "jpg",
    "jpeg",
    "webp",
    "gif",
    "svg",
    "avif",
    "ico",
    "bmp",
    "tif",
    "tiff",
    "heic",
    "service",
    "socket",
    "timer",
    "target",
    "mount",
    "automount",
    "slice",
    "scope",
    "swap",
];

/// Whether the email match `local@domain` is really an address.
fn is_address(local: &str, domain: &str) -> bool {
    let tld = domain
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    // `vite@6.0.0-beta.next`: a package at a version, not a person.
    let version = {
        let mut parts = domain.split('.');
        (0..3).all(|_| {
            parts
                .next()
                .and_then(|p| p.split('-').next())
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        })
    };
    !local.trim_matches(['"', '\\']).is_empty()
        && !local.eq_ignore_ascii_case("git")
        && !version
        && !NOT_A_TLD.contains(&tld.as_str())
}

/// A pairing link (`tamma://pair?v=1&host=…&inv=<token>&…`): everything after the `?`.
fn pairing_link_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile(r#"(?i)tamma://pair\?[^\s"'<>\\]+"#))
}

/// A pairing code: `TM` and two groups of five, as typed: any case, the Crockford look-alikes
/// (`O`, `I`, `L`) included, with `-`, a space or nothing between the parts.
fn pairing_code_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile(r"(?i)TM[- ]?[0-9A-Z]{5}[- ]?[0-9A-Z]{5}"))
}

/// `~name/` (another user's home in shell shorthand). Group 1 is the name.
fn tilde_user_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile(r"~([A-Za-z_][A-Za-z0-9_.\-]{0,31})[/\\]"))
}

/// Number of bytes at `start` that belong to a JSON or Rust string escape begun by backslashes
/// just before it (`\n`, `\\n` in nested JSON, `\u00e9`), or 0. A match must not swallow them,
/// or the line would stop being valid JSON.
fn escape_tail(text: &str, start: usize) -> usize {
    if start == 0 || text.as_bytes()[start - 1] != b'\\' {
        return 0;
    }
    let rest = &text.as_bytes()[start..];
    match rest.first() {
        Some(b'u') if rest.len() >= 5 && rest[1..5].iter().all(u8::is_ascii_hexdigit) => 5,
        Some(b'n' | b't' | b'r' | b'b' | b'f' | b'"' | b'\\' | b'/') => 1,
        _ => 0,
    }
}

/// Whether the character before `at` makes `at` the middle of a word or path, ignoring the
/// letter of an escape such as the `n` of `\n` or the last digit of `\u00e9`.
fn joined_before(text: &str, at: usize) -> bool {
    let Some(prev) = text[..at].chars().next_back() else {
        return false;
    };
    if !(prev.is_alphanumeric() || matches!(prev, '.' | '_' | '-' | '~')) {
        return false;
    }
    let prev_at = at - prev.len_utf8();
    if escape_tail(text, prev_at) != 0 {
        return false;
    }
    let unicode_escape = prev_at >= 5 && {
        let u = prev_at - 4;
        text.as_bytes()[u] == b'u' && escape_tail(text, u) == 5
    };
    !unicode_escape
}

/// Whether the character at `at` continues a word.
fn joined_after(text: &str, at: usize) -> bool {
    text[at..]
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// Replaces the `(start, end)` spans `accept` keeps for each match; `None` when nothing changed.
fn replace_matches(
    input: &str,
    re: &Regex,
    mut accept: impl FnMut(&str, &regex::Captures<'_>) -> Option<(usize, usize)>,
    replacement: &str,
) -> Option<String> {
    let mut out: Option<String> = None;
    let mut last = 0;
    for caps in re.captures_iter(input) {
        let Some((start, end)) = accept(input, &caps) else {
            continue;
        };
        if start >= end || start < last {
            continue;
        }
        let out = out.get_or_insert_with(|| String::with_capacity(input.len()));
        out.push_str(&input[last..start]);
        out.push_str(replacement);
        last = end;
    }
    let mut out = out?;
    out.push_str(&input[last..]);
    Some(out)
}

/// Applies `step` to `text`, keeping it borrowed while nothing changes.
fn apply<'a>(text: Cow<'a, str>, step: impl FnOnce(&str) -> Option<String>) -> Cow<'a, str> {
    match step(&text) {
        Some(changed) => Cow::Owned(changed),
        None => text,
    }
}

fn scrub_emails(text: &str) -> Option<String> {
    if !text.contains('@') && !text.contains("%40") {
        return None;
    }
    replace_matches(
        text,
        email_pattern(),
        |text, caps| {
            let m = caps.get(0)?;
            let domain = caps.get(1)?;
            let start = m.start() + escape_tail(text, m.start());
            let sep = text[start..domain.start()].rfind(['@', '%'])? + start;
            is_address(&text[start..sep], domain.as_str()).then_some((start, m.end()))
        },
        EMAIL_REDACTED,
    )
}

fn scrub_pairing(text: &str) -> Option<String> {
    let links = pairing_link_pattern().find(text).is_some().then(|| {
        pairing_link_pattern()
            .replace_all(text, format!("tamma://pair?{REDACTED}").as_str())
            .into_owned()
    });
    let current = links.as_deref().unwrap_or(text);
    let codes = replace_matches(
        current,
        pairing_code_pattern(),
        |text, caps| {
            let m = caps.get(0)?;
            let start = m.start() + escape_tail(text, m.start());
            (start == m.start() && !joined_before(text, start) && !joined_after(text, m.end()))
                .then_some((start, m.end()))
        },
        REDACTED,
    );
    codes.or(links)
}

/// Scrubs email addresses and Tamma pairing codes and links (not home folders): for text that
/// leaves this computer, such as a request sent to Tamma AI.
///
/// - An email (also quoted, with `%40`, Unicode or a punycode domain) becomes
///   [`EMAIL_REDACTED`]. `git@host` (an SSH remote), assets such as `icon@2x.png`, template
///   units such as `tammad@user.service` and versions such as `vite@6.0.0-beta.1` stay.
/// - A pairing link `tamma://pair?…` keeps only `tamma://pair?` + [`REDACTED`]; a pairing code
///   (`TM-XXXXX-XXXXX`, any case, look-alike letters, space or no separators) becomes
///   [`REDACTED`].
pub fn redact_contacts(input: &str) -> Cow<'_, str> {
    let out = apply(Cow::Borrowed(input), scrub_emails);
    apply(out, scrub_pairing)
}

/// Generic account names that are words in ordinary logs; never replaced on their own.
const GENERIC_ACCOUNTS: &[&str] = &[
    "root",
    "user",
    "users",
    "admin",
    "administrator",
    "runner",
    "ubuntu",
    "ec2-user",
    "vagrant",
    "docker",
    "dev",
    "test",
    "guest",
    "app",
    "build",
    "home",
    "default",
    "public",
    "shared",
    "nobody",
    "daemon",
    "tamma",
    "owner",
    "local",
];

/// Personal-detail scrubbing for log lines, against this computer's own identifiers.
#[derive(Debug)]
pub struct Personal {
    homes: crate::homes::Homes,
    /// The account name, when it is distinctive enough to replace on its own.
    user: Option<String>,
    /// Cheap check that a line might hold anything to scrub. `None` when the pattern built from
    /// this computer's names could not be compiled (for example, past the regex size limit):
    /// then every line is checked, so a bad hint can only cost time, never skip scrubbing.
    hint: Option<Regex>,
}

impl Personal {
    /// Scrubs against these home folders and this account name.
    pub fn new(homes: &[&str], user: Option<&str>) -> Self {
        let user = user
            .map(str::trim)
            .filter(|u| u.chars().count() >= 3)
            .filter(|u| !GENERIC_ACCOUNTS.contains(&u.to_ascii_lowercase().as_str()))
            .map(str::to_owned);
        let mut words: Vec<String> = ["@", "%40", "users", "home", "tm", "tamma://", "~"]
            .iter()
            .map(|w| regex::escape(w))
            .collect();
        for home in homes {
            // The home's last folder (its first word, so `John%20Doe` still hints).
            let last = home
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default();
            match last
                .split(|c: char| !c.is_alphanumeric())
                .find(|w| w.len() >= 2)
            {
                Some(word) => words.push(regex::escape(word)),
                // Nothing distinctive: every line is checked.
                None => words.push(String::new()),
            }
        }
        if let Some(user) = &user {
            words.push(regex::escape(user));
        }
        Personal {
            homes: crate::homes::Homes::new(homes),
            user,
            hint: Regex::new(&format!("(?i){}", words.join("|"))).ok(),
        }
    }

    /// This computer's identifiers (`HOME`, `USERPROFILE`, the account name), read once.
    pub fn local() -> &'static Personal {
        static LOCAL: OnceLock<Personal> = OnceLock::new();
        LOCAL.get_or_init(|| {
            let homes = crate::homes::local_homes();
            let user = ["USER", "USERNAME", "LOGNAME"]
                .iter()
                .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()));
            Personal::new(
                &homes.iter().map(String::as_str).collect::<Vec<_>>(),
                user.as_deref(),
            )
        })
    }

    /// See [`redact_personal`].
    pub fn scrub<'a>(&self, input: &'a str) -> Cow<'a, str> {
        if self.hint.as_ref().is_some_and(|hint| !hint.is_match(input)) {
            return Cow::Borrowed(input);
        }
        let out = match self.homes.scrub(input, crate::homes::Rules::Logs) {
            Cow::Borrowed(_) => Cow::Borrowed(input),
            Cow::Owned(s) => Cow::Owned(s),
        };
        let out = apply(out, scrub_tilde_users);
        let out = apply(out, |t| self.scrub_user(t));
        let out = apply(out, scrub_emails);
        apply(out, scrub_pairing)
    }

    fn scrub_user(&self, text: &str) -> Option<String> {
        let user = self.user.as_deref()?;
        let lower = text.to_ascii_lowercase();
        let needle = user.to_ascii_lowercase();
        let mut out: Option<String> = None;
        let mut last = 0;
        let mut from = 0;
        while let Some(found) = lower[from..].find(&needle) {
            let start = from + found;
            let end = start + needle.len();
            from = start + 1;
            while !lower.is_char_boundary(from) {
                from += 1;
            }
            if start < last
                || !text.is_char_boundary(start)
                || !text.is_char_boundary(end)
                || joined_before(text, start)
                || joined_after(text, end)
            {
                continue;
            }
            let out = out.get_or_insert_with(|| String::with_capacity(text.len()));
            out.push_str(&text[last..start]);
            out.push_str(USER_REDACTED);
            last = end;
        }
        let mut out = out?;
        out.push_str(&text[last..]);
        Some(out)
    }
}

fn scrub_tilde_users(text: &str) -> Option<String> {
    if !text.contains('~') {
        return None;
    }
    replace_matches(
        text,
        tilde_user_pattern(),
        |text, caps| {
            let m = caps.get(0)?;
            let name = caps.get(1)?;
            (!joined_before(text, m.start())).then_some((name.start(), name.end()))
        },
        "",
    )
}

/// Scrubs personal details from a log line. Code, JSON keys and escapes are left as they are,
/// and the line comes back borrowed when there is nothing to scrub.
///
/// This computer's own identifiers are found by value first: its home folders (`HOME`,
/// `USERPROFILE`, their real paths, in any escaping or encoding, see [`crate::homes`]) become
/// [`HOME_REDACTED`] and its account name, as a word of its own, [`USER_REDACTED`]. Then, as a
/// backstop, any user's home in a usual location (`/Users/<name>`, `/home/<name>/…`,
/// `C:\Users\<name>`, UNC, WSL, Git Bash) and `~name/` become `~`, and
/// [`redact_contacts`] removes emails and pairing codes and links.
pub fn redact_personal(input: &str) -> Cow<'_, str> {
    Personal::local().scrub(input)
}

/// Clips `input` to at most `budget` bytes on a char boundary, appending a marker when cut.
pub fn truncate_to_budget(input: &str, budget: usize) -> std::borrow::Cow<'_, str> {
    if input.len() <= budget {
        return std::borrow::Cow::Borrowed(input);
    }
    let keep = budget.saturating_sub(TRUNCATION_MARKER.len());
    let mut cut = keep.min(input.len());
    while cut > 0 && !input.is_char_boundary(cut) {
        cut -= 1;
    }
    std::borrow::Cow::Owned(format!("{}{TRUNCATION_MARKER}", &input[..cut]))
}

/// Redacts, then enforces the byte budget.
pub fn sanitize(input: &str, budget: usize) -> String {
    truncate_to_budget(&redact(input), budget).into_owned()
}

/// Strips ASCII/Unicode control characters (preserving `\n` and `\t`) and Unicode BiDi
/// override/isolate formatting characters that can spoof prompt or terminal layout.
pub fn strip_control_and_bidi(input: &str) -> String {
    input
        .chars()
        .filter(|&c| {
            if c == '\n' || c == '\t' {
                return true;
            }
            if c.is_control() {
                return false;
            }
            !matches!(
                c,
                '\u{061C}'
                    | '\u{200E}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
        })
        .collect()
}

/// Replacement for non-home local filesystem absolute paths in [`redact_local_paths`].
pub const LOCAL_PATH_REDACTED: &str = "[LOCAL_PATH]";

fn http_url_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile(r#"(?i)https?://(?:\[[0-9a-f:.]+\])?[^\s"'`<>)\]}]+"#))
}

fn unix_local_path_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        compile(r#"(?:file://)?/[^\s"'`<>()\[\]{},;:=/?]+(?:/[^\s"'`<>()\[\]{},;=/]+)+"#)
    })
}

fn windows_local_path_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        compile(
            r#"(?i)(?:file:///)?[A-Z]:(?:\\{1,2}|/)[^\s"'`<>()\[\]{},;]+|\\\\[A-Za-z0-9._\-]+\\[^\s"'`<>()\[\]{},;]+"#,
        )
    })
}

fn path_joined_before(text: &str, at: usize) -> bool {
    let Some(prev) = text[..at].chars().next_back() else {
        return false;
    };
    if !(prev.is_alphanumeric() || matches!(prev, '.' | '_' | '-' | '/' | ':' | '~')) {
        return false;
    }
    let prev_at = at - prev.len_utf8();
    escape_tail(text, prev_at) == 0
}

fn http_url_spans(text: &str) -> Vec<(usize, usize)> {
    if !text.contains("://") {
        return Vec::new();
    }
    http_url_pattern()
        .find_iter(text)
        .map(|m| (m.start(), m.end()))
        .collect()
}

fn inside_any_span(pos: usize, spans: &[(usize, usize)]) -> bool {
    spans.iter().any(|&(start, end)| pos >= start && pos < end)
}

/// Scrubs non-home local absolute paths (general multi-segment Unix paths such as `/etc/...`,
/// `/data/team/repo`, Windows `C:\...`, and UNC shares) while leaving relative repo paths
/// (`src/app.rs`, `vendor/model`), `~/...`, and full `http://` / `https://` URLs (including
/// path-like query parameters) intact.
pub fn redact_local_paths(input: &str) -> Cow<'_, str> {
    let out = apply(Cow::Borrowed(input), |t| {
        if !t.contains('/') {
            return None;
        }
        let urls = http_url_spans(t);
        replace_matches(
            t,
            unix_local_path_pattern(),
            |text, caps| {
                let m = caps.get(0)?;
                let start = m.start() + escape_tail(text, m.start());
                if inside_any_span(start, &urls) || path_joined_before(text, start) {
                    return None;
                }
                Some((start, m.end()))
            },
            LOCAL_PATH_REDACTED,
        )
    });
    apply(out, |t| {
        if !t.contains(':') && !t.contains("\\\\") {
            return None;
        }
        let urls = http_url_spans(t);
        replace_matches(
            t,
            windows_local_path_pattern(),
            |text, caps| {
                let m = caps.get(0)?;
                let start = m.start() + escape_tail(text, m.start());
                if inside_any_span(start, &urls) || path_joined_before(text, start) {
                    return None;
                }
                Some((start, m.end()))
            },
            LOCAL_PATH_REDACTED,
        )
    })
}

/// A path below a home folder [`redact_personal`] already shortened (`~/a`, `~\a`, escaped `~\\a`).
/// A folder name may hold a space (`Application Support`), so a following word that itself
/// goes on into a path is part of it; a word with a `:` (a web address, `C:\`) is not.
fn below_home_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        compile(
            r#"~[/\\][^\s"'`<>()\[\]{},;:]*(?: [^\s"'`<>()\[\]{},;:/\\]+[/\\][^\s"'`<>()\[\]{},;:]*)*"#,
        )
    })
}

/// Replaces what is left of a path below a home folder (`~/.claude/settings.json`,
/// `~\AppData\Local\..`) with [`LOCAL_PATH_REDACTED`]. [`redact_personal`] takes the account out
/// of such a path and keeps the rest; text where the path has no use (a failure's cause) drops
/// the rest too. Run it after [`redact_personal`], which shortens a home folder to `~`.
pub fn redact_paths_below_home(input: &str) -> Cow<'_, str> {
    if !input.contains('~') {
        return Cow::Borrowed(input);
    }
    below_home_pattern().replace_all(input, LOCAL_PATH_REDACTED)
}

fn strip_key_control_and_bidi(input: &str) -> String {
    input
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061C}'
                        | '\u{200E}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
        .collect()
}

/// Defense-in-depth sanitizer for history/transcript text returned to agents or models:
/// scrubs secrets/tokens, scrubs personal/local home paths and contacts, scrubs non-home
/// local absolute paths, strips control and BiDi spoofing characters (preserving `\n` and `\t`),
/// and enforces the UTF-8 byte budget.
pub fn sanitize_history_text(input: &str, budget: usize) -> String {
    let redacted = redact(input);
    let personal = redact_personal(&redacted);
    let paths = redact_local_paths(&personal);
    let cleaned = strip_control_and_bidi(&paths);
    truncate_to_budget(&cleaned, budget).into_owned()
}

/// Text Tamma posts where other people read it (an issue it files): credentials ([`redact`]
/// and [`redact_known_tokens`]), personal details and home folders ([`redact_personal`]), other
/// local absolute paths ([`redact_local_paths`]), and control and BiDi characters (keeping `\n`
/// and `\t`). Scrubbing the result again changes nothing, so a preview built from it is
/// exactly what is posted.
pub fn scrub_for_posting(input: &str) -> String {
    let secrets = redact_known_tokens(&redact(input));
    let personal = redact_personal(&secrets);
    let paths = redact_local_paths(&personal);
    strip_control_and_bidi(&paths)
}

/// Recursively scrubs a JSON value for history outputs: strips control/BiDi characters from
/// object keys, redacts values under credential-shaped keys (replacing them with [`REDACTED`]),
/// and applies [`sanitize_history_text`] to every string value.
pub fn scrub_history_json(value: serde_json::Value, string_budget: usize) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    let clean_key = strip_key_control_and_bidi(&k);
                    let normalized_key: String =
                        clean_key.chars().filter(|c| !c.is_whitespace()).collect();
                    if is_sensitive_key(&clean_key)
                        || is_sensitive_key(&normalized_key)
                        || is_sensitive_key(&k)
                    {
                        (clean_key, serde_json::Value::String(REDACTED.to_owned()))
                    } else {
                        (clean_key, scrub_history_json(v, string_budget))
                    }
                })
                .collect(),
        ),
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .into_iter()
                .map(|v| scrub_history_json(v, string_budget))
                .collect(),
        ),
        serde_json::Value::String(s) => {
            serde_json::Value::String(sanitize_history_text(&s, string_budget))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(prefix: &[&str], body_len: usize) -> String {
        let mut s: String = prefix.concat();
        s.push_str(&"A1b2C3d4".repeat(body_len / 8 + 1)[..body_len]);
        s
    }

    #[test]
    fn every_token_pattern_compiles_and_none_is_dropped() {
        assert_eq!(token_patterns().len(), TOKEN_PATTERNS.len());
        for (re, src) in token_patterns().iter().zip(TOKEN_PATTERNS) {
            assert_eq!(re.as_str(), *src);
        }
        let samples = [
            format!("{}{}", "tamma_agent_", "ab".repeat(32)),
            fake(&["sk", "_live_"], 24),
            fake(&["gh", "o_"], 36),
            fake(&["xo", "xp-"], 24),
            format!("{}{}", "AIza", "B".repeat(35)),
            format!("{}.{}.{}", "eyJhbGciOiJI", "eyJzdWIiOiIx", "c2lnbmF0dXJl"),
        ];
        for sample in samples {
            let out = redact(&format!("value {sample} end"));
            assert!(!out.contains(&sample), "leaked: {out}");
            assert!(out.contains(REDACTED), "no marker: {out}");
        }
    }

    #[test]
    fn a_path_below_a_home_folder_is_replaced_whole() {
        for (text, want) in [
            (
                "could not read ~/.claude/settings.json: denied",
                "could not read [LOCAL_PATH]: denied",
            ),
            (
                r"open ~\AppData\Local\Temp\x.json now",
                "open [LOCAL_PATH] now",
            ),
            (r#"{"p":"~\\AppData\\x"}"#, r#"{"p":"[LOCAL_PATH]"}"#),
            (
                "~/Library/Application Support/App/db is locked",
                "[LOCAL_PATH] is locked",
            ),
            (
                "~/a and https://example.org/b",
                "[LOCAL_PATH] and https://example.org/b",
            ),
            (
                "about ~5 files in src/app.rs",
                "about ~5 files in src/app.rs",
            ),
        ] {
            assert_eq!(redact_paths_below_home(text), want);
        }
    }

    #[test]
    fn scrubs_known_token_shapes() {
        let samples = [
            fake(&["sk", "-", "ant", "-", "api03-"], 40),
            fake(&["sk", "-", "proj", "-"], 40),
            fake(&["sk", "-"], 40),
            fake(&["gh", "p_"], 36),
            fake(&["github", "_pat_"], 40),
            fake(&["lin", "_api_"], 32),
            fake(&["xo", "xb-"], 24),
            format!("{}{}", "AKIA", "ABCDEFGHIJKLMNOP"),
        ];
        for secret in samples {
            let line = format!("provider said {secret} ok");
            let out = redact(&line);
            assert!(!out.contains(&secret), "leaked: {out}");
            assert!(out.contains(REDACTED), "no marker: {out}");
            assert!(out.starts_with("provider said "));
        }
    }

    #[test]
    fn scrubs_sensitive_keys_in_json_and_logfmt() {
        let line = r#"{"msg":"auth","api_key":"abc123","password":"hunter2","user":"me"}"#;
        let out = redact(line);
        assert!(!out.contains("abc123"));
        assert!(!out.contains("hunter2"));
        assert!(out.contains(r#""user":"me""#));
        assert!(out.contains(r#""api_key":"[REDACTED]""#));

        let escaped = r#"{"fields":"{\"token\":\"zzz-secret\"}"}"#;
        assert!(!redact(escaped).contains("zzz-secret"));

        let env = "OPENAI_API_KEY=xxxxxxxxxxxx PATH=/bin";
        let out = redact(env);
        assert!(!out.contains("xxxxxxxxxxxx"));
        assert!(out.contains("PATH=/bin"));
    }

    #[test]
    fn scrubs_url_userinfo_and_quoted_shell_assignments() {
        let url_cmd = "curl https://demo:example@localhost:8080/status";
        let out = redact(url_cmd);
        assert_eq!(out, "curl https://[REDACTED]@localhost:8080/status");
        // `@` in URL path or query is not userinfo and stays intact.
        assert_eq!(
            redact("curl https://unpkg.com/@scope/pkg?ref=a@b"),
            "curl https://unpkg.com/@scope/pkg?ref=a@b"
        );

        let single = "API_TOKEN='sample private value' npm test";
        assert_eq!(redact(single), "API_TOKEN='[REDACTED]' npm test");

        let double = r#"API_TOKEN="sample private value" npm test"#;
        assert_eq!(redact(double), r#"API_TOKEN="[REDACTED]" npm test"#);

        let exported_single = "export API_TOKEN='sample private value' && npm test";
        assert_eq!(
            redact(exported_single),
            "export API_TOKEN='[REDACTED]' && npm test"
        );

        let exported_double = r#"export MY_SECRET="two words" && npm test"#;
        assert_eq!(
            redact(exported_double),
            r#"export MY_SECRET="[REDACTED]" && npm test"#
        );

        // Quoted whole assignments (`env 'KEY=a b'`, `export "KEY=a b"`, `export 'KEY=a b'`),
        // ANSI-C `$'...'`, shell-escaped single quotes, and backslash-escaped spaces.
        assert_eq!(
            redact("env 'API_TOKEN=sample private value' npm test"),
            "env 'API_TOKEN=[REDACTED]' npm test"
        );
        assert_eq!(
            redact(r#"export "API_TOKEN=a b" && npm test"#),
            r#"export "API_TOKEN=[REDACTED]" && npm test"#
        );
        assert_eq!(
            redact("export 'API_TOKEN=a b' && npm test"),
            "export 'API_TOKEN=[REDACTED]' && npm test"
        );
        assert_eq!(
            redact("API_TOKEN=$'sample private value' npm test"),
            "API_TOKEN=$'[REDACTED]' npm test"
        );
        assert_eq!(
            redact(r"export API_TOKEN=$'sample\' private value'; npm test"),
            "export API_TOKEN=$'[REDACTED]'; npm test"
        );
        assert_eq!(
            redact(r"env $'API_TOKEN=sample\' private value' npm test"),
            "env $'API_TOKEN=[REDACTED]' npm test"
        );
        assert_eq!(
            redact(r"API_TOKEN='can'\''t leak this' npm test"),
            "API_TOKEN='[REDACTED]' npm test"
        );
        assert_eq!(
            redact(r"API_TOKEN=sample\ private\ value npm test"),
            "API_TOKEN=[REDACTED] npm test"
        );
    }

    #[test]
    fn keeps_json_valid_for_unquoted_sensitive_values_and_containers() {
        let line = r#"{"usage":{"input_tokens":28,"output_tokens":4520,"cached_input_tokens":334000},"token":12345,"credentials":{"api_key":"secret123","ok":true}}"#;
        let out = redact(line);
        let parsed: serde_json::Value =
            serde_json::from_str(&out).unwrap_or_else(|e| panic!("invalid JSON: {e}\n{out}"));
        assert_eq!(parsed["usage"]["input_tokens"], REDACTED);
        assert_eq!(parsed["usage"]["output_tokens"], REDACTED);
        assert_eq!(parsed["usage"]["cached_input_tokens"], REDACTED);
        assert_eq!(parsed["token"], REDACTED);
        assert_eq!(parsed["credentials"]["api_key"], REDACTED);
        assert_eq!(parsed["credentials"]["ok"], true);

        let escaped = r#"{"msg":"{\"input_tokens\":28,\"api_key\":\"abc\"}"}"#;
        let out_escaped = redact(escaped);
        let parsed_outer: serde_json::Value = serde_json::from_str(&out_escaped)
            .unwrap_or_else(|e| panic!("invalid outer JSON: {e}\n{out_escaped}"));
        let inner = parsed_outer["msg"].as_str().unwrap();
        let parsed_inner: serde_json::Value = serde_json::from_str(inner)
            .unwrap_or_else(|e| panic!("invalid inner JSON: {e}\n{inner}"));
        assert_eq!(parsed_inner["input_tokens"], REDACTED);
        assert_eq!(parsed_inner["api_key"], REDACTED);
    }

    #[test]
    fn known_tokens_only_in_prose() {
        let key = fake(&["sk", "-", "ant", "-", "api03-"], 40);
        let gh = fake(&["gh", "p_"], 36);
        let text = format!(
            "Fix the token expiry and the password: validation bug in \
             disk-usage-monitoring-service-for-teams; my key is {key} and ({gh})"
        );
        let out = redact_known_tokens(&text);
        assert!(!out.contains(&key) && !out.contains(&gh), "{out}");
        for word in [
            "sk-adapter-cloudflare",
            "sk-loading-skeleton",
            "use sk-adapter-cloudflare-workers here",
        ] {
            assert_eq!(redact_known_tokens(word), word);
            assert_eq!(redact(word), word);
        }
        assert_eq!(sk_key_tail("adapter-cloudflare"), "adapter".len());
        // Keys whose bodies hold dashes are keys, whole (assembled so no literal key sits here).
        for dashed in [
            ["sk", "or", "v1", &"0a1b2c3d".repeat(8)].join("-"),
            ["sk", "None", "Ab12Cd34Ef56Gh78Ij90Kl12"].join("-"),
            ["sk", "Ab3x", "9KqZ_t7Lm2Np4Rs"].join("-"),
            [
                "sk", "q", "w", "e", "r", "t9", "y", "u", "i", "o", "p", "a", "s",
            ]
            .join("-"),
        ] {
            let text = format!("key {dashed} end");
            assert_eq!(redact_known_tokens(&text), format!("key {REDACTED} end"));
            assert_eq!(redact(&text), format!("key {REDACTED} end"));
            assert_eq!(sk_key_tail(&dashed[3..]), dashed.len() - 3);
        }
        assert_eq!(sk_key_tail("proj-Ab12-cd_34"), "Ab12-cd_34".len());
        // Stripe secret and restricted keys; snake_case words that merely contain `sk_live_` stay.
        for stripe in [
            ["sk", "live", "Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9"].join("_"),
            ["rk", "test", "Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9"].join("_"),
        ] {
            let text = format!("key {stripe} end");
            assert_eq!(redact_known_tokens(&text), format!("key {REDACTED} end"));
            assert_eq!(redact(&text), format!("key {REDACTED} end"));
        }
        let word = ["task", "live", "reporting"].join("_");
        assert_eq!(redact_known_tokens(&word), word);
        let task_id = "task-019d4f2a-1234-7abc-89de-0123456789ab";
        assert_eq!(redact(task_id), task_id);
        assert_eq!(redact_known_tokens(task_id), task_id);
        assert!(
            out.contains(&format!("my key is {REDACTED} and ({REDACTED})")),
            "{out}"
        );
        assert!(out.starts_with("Fix the token expiry and the password: validation bug in disk-usage-monitoring-service-for-teams;"), "{out}");
    }

    #[test]
    fn long_sk_runs_are_checked_in_linear_time() {
        // Quadratic scanning would take minutes here; linear scanning takes milliseconds.
        let run = "sk-a-".repeat(40_000);
        let started = std::time::Instant::now();
        let logged = redact(&run);
        let prose = redact_known_tokens(&run);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // Past the scan cap a run counts as a key, so it fails closed.
        assert_eq!(logged, REDACTED);
        assert_eq!(prose, REDACTED);
        assert!(sk_key_tail(&run[3..]) > SK_SCAN_CAP);
        // A multi-byte character right at the scan cap never splits (it used to panic).
        for pad in 250..262 {
            let text = format!("sk-{}{}", "a-".repeat(pad / 2), "\u{645}\u{62d}".repeat(4));
            for cut in 0..6 {
                let shifted = format!("{}{text}", "b".repeat(cut));
                let _ = redact(&shifted);
                let _ = redact_known_tokens(&shifted);
                let _ = sk_key_tail(&shifted[shifted.find("sk-").unwrap_or(0) + 3..]);
            }
        }
        let arabic_after = format!("sk-adapter-cloudflare {}", "\u{645}".repeat(200));
        assert_eq!(redact(&arabic_after), arabic_after);
        // Below the cap, kebab-case names are still words.
        let short = ["sk-a-".repeat(20), "end".into()].concat();
        assert_eq!(redact(&short), short);
    }

    /// The usual-location patterns alone: no home or account name of this computer.
    fn backstop(text: &str) -> String {
        Personal::new(&[], None).scrub(text).into_owned()
    }

    /// Paths are assembled at runtime so the source never holds a real-looking home folder.
    const U: &str = "Users";

    #[test]
    fn personal_details_are_scrubbed() {
        let email = ["sam.lee+tamma", "example.org"].join("@");
        let line = format!("signed in as {email}, home /{U}/sam/Code/app");
        assert_eq!(backstop(&line), "signed in as [EMAIL], home ~/Code/app");
        assert_eq!(backstop("cwd=/home/sam/w"), "cwd=~/w");
        assert_eq!(
            backstop(&format!(r"opened C:\{U}\Sam\proj")),
            r"opened ~\proj"
        );
        assert_eq!(backstop("d:/users/sam/x"), "~/x");
        assert_eq!(
            backstop("pair with TM-7K3QX-M9P2R now"),
            format!("pair with {REDACTED} now")
        );
        assert_eq!(backstop("code tm-7k3qx-m9p2r"), format!("code {REDACTED}"));
    }

    #[test]
    fn windows_names_with_spaces_and_escaped_separators_are_scrubbed() {
        assert_eq!(
            backstop(&format!(r"bin C:\{U}\John Doe\.cargo\bin")),
            r"bin ~\.cargo\bin"
        );
        assert_eq!(backstop(&format!(r"at C:\{U}\O'Connor\app")), r"at ~\app");
        // A `Debug`-printed path inside a JSON string: every separator escaped twice.
        let debug = format!(r#"{{"path":"\"C:\\\\{U}\\\\Sam\\\\app\""}}"#);
        let out = backstop(&debug);
        assert!(!out.contains("Sam"), "{out}");
        serde_json::from_str::<serde_json::Value>(&out).expect("still valid JSON");
    }

    #[test]
    fn homes_in_other_spellings_are_scrubbed() {
        for (text, want) in [
            (format!(r"\\server\{U}\sam\p"), r"~\p".to_owned()),
            (format!(r"\\?\UNC\server\{U}\sam\p"), r"~\p".to_owned()),
            (format!("//server/{U}/sam/p"), "~/p".to_owned()),
            (format!("/mnt/c/{U}/sam/p"), "~/p".to_owned()),
            (format!("/c/{U}/sam/p"), "~/p".to_owned()),
            (format!("/System/Volumes/Data/{U}/sam/p"), "~/p".to_owned()),
            (format!("/private/{U}/sam/p"), "~/p".to_owned()),
            ("/var/home/sam/p".to_owned(), "~/p".to_owned()),
            (format!("file:///C%3A/{U}/sam/p"), "file:///~/p".to_owned()),
            ("cd ~sam/p".to_owned(), "cd ~/p".to_owned()),
        ] {
            let out = backstop(&format!("at {text} ok"));
            assert_eq!(out, format!("at {want} ok"), "{text}");
        }
        // `\\n` (nested JSON) right before a path is an escape, not part of a word.
        let nested = format!(r#"{{"detail":"\"err\\n/{U}/sam/x\""}}"#);
        let out = backstop(&nested);
        assert!(!out.contains("sam"), "{out}");
        serde_json::from_str::<serde_json::Value>(&out).expect("still valid JSON");
    }

    #[test]
    fn this_computers_home_and_name_are_scrubbed_in_any_encoding() {
        // A home outside the usual locations is only known by value.
        let home = "/srv/people/dana kim";
        let me = Personal::new(&[home], Some("danak"));
        for text in [
            format!("{home}/app"),
            "/srv/people/dana%20kim/app".to_owned(),
            serde_json::to_string(&format!("{home}/app")).unwrap(),
        ] {
            let out = me.scrub(&text).into_owned();
            assert!(!out.contains("dana"), "{text} -> {out}");
        }
        let windows = Personal::new(&[r"D:\Profiles\danak"], None);
        for text in [
            r"D:\Profiles\danak\app".to_owned(),
            r"D:\\Profiles\\danak\\app".to_owned(),
            r"D:\\\\Profiles\\\\danak\\\\app".to_owned(),
            "D:/Profiles/danak/app".to_owned(),
        ] {
            let out = windows.scrub(&text).into_owned();
            assert!(!out.contains("danak"), "{text} -> {out}");
        }
        assert_eq!(me.scrub("user=danak ok").as_ref(), "user=[USER] ok");
        assert_eq!(me.scrub("danakota stays").as_ref(), "danakota stays");
        let generic = Personal::new(&[], Some("runner"));
        assert_eq!(generic.scrub("test runner").as_ref(), "test runner");
    }

    #[test]
    fn pairing_links_and_codes_are_scrubbed_in_any_form() {
        let link = "tamma://pair?v=1&host=abc&inv=Zq9Zq9Zq9Zq9&exp=1";
        assert_eq!(
            backstop(&format!("bad qr {link} here")),
            format!("bad qr tamma://pair?{REDACTED} here")
        );
        let query = redact("https://x.test/p?v=1&inv=Zq9Zq9Zq9Zq9&exp=1");
        assert!(!query.contains("Zq9Zq9"), "{query}");
        for code in [
            "TM-7K3QX-M9P2O",
            "tm 7k3qx m9p2r",
            "TM7K3QXM9P2R",
            "TM-7I3QX-M9L2R",
        ] {
            assert_eq!(
                backstop(&format!("code {code}.")),
                format!("code {REDACTED}."),
                "{code}"
            );
        }
        let json = backstop("{\"m\":\"x\\nTM-7K3QX-M9P2R\"}");
        assert_eq!(json, format!("{{\"m\":\"x\\n{REDACTED}\"}}"));
    }

    #[test]
    fn emails_in_unusual_forms_are_scrubbed() {
        for text in [
            "sam%40example.org".to_owned(),
            format!("{}@example.com", "\"john.doe\""),
            ["alice", "münchen.de"].join("@"),
            ["josé", "example.org"].join("@"),
            ["j.osé.smith", "example.org"].join("@"),
            ["user", "example.xn--p1ai"].join("@"),
            ["alice", "10x.com"].join("@"),
            ["Sam.Lee", "Example.ORG"].join("@"),
        ] {
            let out = backstop(&format!("to {text} ok"));
            assert_eq!(out, "to [EMAIL] ok", "{text}");
        }
        let query = backstop("GET /v1/auth?email=sam%40example.org");
        assert_eq!(query, "GET /v1/auth?email=[EMAIL]");
    }

    #[test]
    fn personal_scrub_leaves_code_and_urls() {
        for kept in [
            "git@github.com:tam-ma/tamma-desktop.git",
            "assets/icon@2x.png and logo@3x.webp",
            "icon@1.5x.png icon@2X.png logo@dark.svg",
            "react@18.3.1 and @types/node vite@6.0.0-beta.next crate@1.2.3+build.sha",
            "tammad@user.service",
            "https://example.com/home/about",
            "https://home/carol s3://home/carol/x http://[::1]/home/about",
            "GET /home/about and /home/hero.tsx",
            "path:/users/me https:/users/profile",
            "src/home/mod.rs and ./Users/list.tsx",
            "Item-ABCDE-FGHJK and TM-ABCD-EFGHJ ATM-12345-67890",
            "user@localhost",
            "{\"email_count\":3,\"path\":\"~/Code\"}",
        ] {
            assert_eq!(backstop(kept), kept);
        }
        // A JSON escape letter right before a drive-like root is not a drive.
        let json = format!(r#"{{"m":"a\r:\\{U}\\sam\\x"}}"#);
        serde_json::from_str::<serde_json::Value>(&backstop(&json)).expect("still valid JSON");
    }

    #[test]
    fn personal_scrub_keeps_json_valid() {
        let email = ["sam", "example.org"].join("@");
        let value = serde_json::json!({
            "fields": {
                "message": format!("line\n{email}\t/{U}/sam/x\nC:\\{U}\\Sam\\y \u{e9} {email}"),
                "nested": format!("{{\"cwd\":\"/home/sam/w\",\"who\":\"{email}\",\"m\":\"a\\n{email}\"}}"),
            }
        });
        let line = value.to_string();
        let out = backstop(&line);
        let parsed: serde_json::Value =
            serde_json::from_str(&out).unwrap_or_else(|e| panic!("invalid JSON: {e}\n{out}"));
        assert!(!out.contains("sam"), "{out}");
        assert!(!out.contains("Sam"), "{out}");
        assert_eq!(
            parsed["fields"]["message"],
            "line\n[EMAIL]\t~/x\n~\\y \u{e9} [EMAIL]"
        );
        let nested: serde_json::Value =
            serde_json::from_str(parsed["fields"]["nested"].as_str().unwrap()).unwrap();
        assert_eq!(nested["cwd"], "~/w");
        assert_eq!(nested["who"], "[EMAIL]");
        assert_eq!(nested["m"], "a\n[EMAIL]");
        // An escape such as `\u00e9` right before an address is kept whole.
        let escaped = format!(r#"{{"m":"\u00e9{email}"}}"#);
        assert_eq!(backstop(&escaped), r#"{"m":"\u00e9[EMAIL]"}"#);
    }

    #[test]
    fn a_clean_line_is_returned_without_copying() {
        let line = r#"{"level":"INFO","message":"started","port":4000}"#;
        assert!(matches!(redact_personal(line), Cow::Borrowed(_)));
        assert!(matches!(redact_contacts(line), Cow::Borrowed(_)));
    }

    #[test]
    fn scrubs_bearer_headers() {
        let out = redact("Authorization: Bearer abcdefghijklmnop.qrs");
        assert!(!out.contains("abcdefghijklmnop"));
    }

    #[test]
    fn budget_truncates_on_char_boundary() {
        let input = "é".repeat(100);
        let out = truncate_to_budget(&input, 51);
        assert!(out.len() <= 51);
        assert!(out.ends_with(TRUNCATION_MARKER));
        assert_eq!(truncate_to_budget("short", 64), "short");
        let big = "x".repeat(DEFAULT_LOG_BUDGET * 2);
        assert!(sanitize(&big, DEFAULT_LOG_BUDGET).len() <= DEFAULT_LOG_BUDGET);
    }

    #[test]
    fn history_sanitization_scrubs_local_paths_and_json_keys() {
        let input = "cfg=/etc/secret.conf sock=/var/run/daemon.sock tmp=/tmp/work/out \
             unicode=/tmp/資料 \
             rel_eq=src/lib.rs=/tmp/private \
             opt=/opt/tools/bin/run priv=/private/var/db/x custom=/data/team/repo \
             win=D:\\Secrets\\creds.txt unc=\\\\fileserver\\share\\doc \
             keep_rel=src/lib.rs keep_pair=vendor/model \
             keep_url=https://example.com/opt/docs/guide \
             keep_query=https://example.com/view?path=/etc/config&dir=/data/team/repo \
             keep_ipv6=http://[::1]/view?path=/data/team/repo \
             keep_tilde=~/repo/main.rs";
        let out = sanitize_history_text(input, 4096);
        for leaked in [
            "/etc/secret.conf",
            "/var/run/daemon.sock",
            "/tmp/work/out",
            "/tmp/資料",
            "/tmp/private",
            "/opt/tools/bin/run",
            "/private/var/db/x",
            "custom=/data/team/repo",
            "D:\\Secrets\\creds.txt",
            "\\\\fileserver\\share\\doc",
        ] {
            assert!(!out.contains(leaked), "local path leaked: {leaked}");
        }
        assert!(out.contains(LOCAL_PATH_REDACTED));
        for kept in [
            "src/lib.rs",
            "vendor/model",
            "https://example.com/opt/docs/guide",
            "https://example.com/view?path=/etc/config&dir=/data/team/repo",
            "http://[::1]/view?path=/data/team/repo",
            "~/repo/main.rs",
        ] {
            assert!(out.contains(kept), "non-local path/url broken: {kept}");
        }

        let mut obj = serde_json::Map::new();
        obj.insert("tok\u{202E}en".into(), serde_json::json!("raw-secret-val"));
        obj.insert("tok\ten".into(), serde_json::json!("tabbed-secret-val"));
        obj.insert(
            "api \n key".into(),
            serde_json::json!("spaced-newline-secret"),
        );
        obj.insert("safe\x07_key".into(), serde_json::json!("/data/team/repo"));
        let scrubbed = scrub_history_json(serde_json::Value::Object(obj), 4096);
        let map = scrubbed.as_object().expect("json object");
        assert_eq!(map.get("token"), Some(&serde_json::json!("[REDACTED]")));
        assert!(map.get("tok\u{202E}en").is_none());
        assert!(map.get("tok\ten").is_none());
        assert_eq!(map.get("api  key"), Some(&serde_json::json!("[REDACTED]")));
        let safe_val = map
            .get("safe_key")
            .and_then(|v| v.as_str())
            .expect("cleaned key present");
        assert!(!safe_val.contains("/data/team/repo"));
        assert!(safe_val.contains(LOCAL_PATH_REDACTED));
    }
}

#[cfg(test)]
#[test]
fn a_hint_too_large_to_compile_still_scrubs_every_line() {
    // A home folder name long enough that the case-insensitive hint exceeds the regex size limit.
    let long_name = "k".repeat(400_000);
    let home = format!("/home/{long_name}");
    let personal = Personal::new(&[home.as_str()], Some("alice-example"));
    assert!(
        personal.hint.is_none(),
        "the oversized hint must not compile"
    );
    let line = "sent to someone@example.org by alice-example";
    let out = personal.scrub(line);
    assert!(!out.contains("someone@example.org"), "{out}");
    assert!(!out.contains("alice-example"), "{out}");
    assert!(out.contains(EMAIL_REDACTED), "{out}");
}

#[cfg(test)]
#[test]
fn text_scrubbed_for_posting_has_no_token_home_or_local_path_and_is_stable() {
    let token = format!("ghp_{}", "x1".repeat(18));
    let home = format!("/Users/{}/projects/app/.env", "pat-example");
    let input = format!(
        "Seen with {token} in {home}\nand /var/lib/app/data.db\tagain\u{202E}x\nsrc/app.rs stays"
    );
    let out = scrub_for_posting(&input);
    assert!(!out.contains(&token), "{out}");
    assert!(!out.contains("pat-example"), "{out}");
    assert!(!out.contains("/var/lib/app"), "{out}");
    assert!(!out.contains('\u{202E}'), "{out}");
    assert!(out.contains("src/app.rs stays"), "{out}");
    assert!(out.contains('\n') && out.contains('\t'), "{out}");
    assert_eq!(scrub_for_posting(&out), out);
}
