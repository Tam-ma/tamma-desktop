//! Secret scrubbing and byte budgets for diagnostics.
//!
//! Applied to every structured log line (and any diagnostic payload) **before** it is
//! serialized to disk: well-known credential shapes and the values of sensitive JSON keys are
//! replaced with `[REDACTED]`, and the result is clipped to a byte budget on a UTF-8 boundary.
//!
//! The patterns below are deliberately written so the source never contains a literal
//! credential prefix (the public-repo guard greps for those).

use std::sync::OnceLock;

use regex::Regex;

/// Replacement marker for scrubbed secrets.
pub const REDACTED: &str = "[REDACTED]";

/// Default per-line diagnostic budget: 64 KiB.
pub const DEFAULT_LOG_BUDGET: usize = 64 * 1024;

const TRUNCATION_MARKER: &str = "…[truncated]";

fn token_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            r"tamma_agent_[0-9a-f]{64}",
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
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    })
}

fn bearer_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(bearer|basic|token)\s+[A-Za-z0-9._~+/\-]{8,}=*").unwrap_or_else(|_| {
            // The literal pattern is valid; this branch is unreachable.
            Regex::new("$^").unwrap_or_else(|_| unreachable!())
        })
    })
}

/// Returns whether a field/key name matches the sensitive credential key pattern.
pub fn is_sensitive_key(key: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:password|passwd|secret|token|api[_\-]?key|authorization|cookie|credential|private[_\-]?key)",
        )
        .unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!()))
    });
    re.is_match(key)
}

fn sensitive_key_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // "key": "value" (JSON) and key=value (logfmt / env) for sensitive key names. JSON
        // log lines escape inner quotes, so match both `"` and `\"` delimiters.
        // Exclude `{`, `[`, `]` from the unquoted value branch so structured JSON containers
        // are left intact for inner-field scrubbing.
        Regex::new(
            r#"(?i)((?:\\?")?[a-z0-9_\-]*(?:password|passwd|secret|token|api[_\-]?key|authorization|cookie|credential|private[_\-]?key)[a-z0-9_\-]*(?:\\?")?\s*[:=]\s*)(\\?"(?:[^"\\]|\\[^"])*\\?"|[^\s,}&{\[\]]+)"#,
        )
        .unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!()))
    })
}

/// Scrubs credential-shaped substrings and sensitive key values.
pub fn redact(input: &str) -> String {
    // Header-style credentials first, so the key/value pass below cannot split them.
    let mut out = bearer_pattern()
        .replace_all(input, |caps: &regex::Captures<'_>| {
            format!("{} {REDACTED}", &caps[1])
        })
        .into_owned();
    out = sensitive_key_pattern()
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let prefix = &caps[1];
            let value = &caps[2];
            let quote = if value.starts_with("\\\"") {
                "\\\""
            } else if value.starts_with('"') {
                "\""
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

/// Replaces `sk-` keys with [`REDACTED`]. With `word_start`, a key must start a word, so
/// `disk-usage-...` is never touched.
fn redact_sk_keys(input: &str, word_start: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last = 0;
    for (at, prefix) in input.match_indices("sk-") {
        if at < last {
            continue;
        }
        let joined = input[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-'));
        if word_start && joined {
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

/// Replacement for an email address in [`redact_personal`].
pub const EMAIL_REDACTED: &str = "[EMAIL]";

/// Replacement for a home folder (`/Users/<name>`, `/home/<name>`, `C:\Users\<name>`).
pub const HOME_REDACTED: &str = "~";

fn email_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[A-Za-z0-9._%+\-]+@([A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)*\.[A-Za-z]{2,})")
            .unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!()))
    })
}

fn unix_home_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"/(?:Users|home)/[^/\\"'\s<>|:*?,;()\[\]{}]+"#)
            .unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!()))
    })
}

fn windows_home_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // One or two backslashes per separator: JSON log lines escape them.
        Regex::new(r#"(?i)[a-z]:(?:\\{1,2}|/)users(?:\\{1,2}|/)[^/\\"'\s<>|:*?,;()\[\]{}]+"#)
            .unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!()))
    })
}

fn pairing_code_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // `TM-` + two groups of five Crockford base32 characters (no I, L, O, U).
        Regex::new(r"(?i)TM-[0-9A-HJKMNP-TV-Z]{5}-[0-9A-HJKMNP-TV-Z]{5}")
            .unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!()))
    })
}

/// Number of bytes at `start` that belong to a JSON or Rust string escape begun by a backslash
/// just before it (`\n`, `\"`, `\u00e9`), or 0. A match must not swallow them, or the line
/// would stop being valid JSON.
fn escape_tail(text: &str, start: usize) -> usize {
    let slashes = text.as_bytes()[..start]
        .iter()
        .rev()
        .take_while(|b| **b == b'\\')
        .count();
    if slashes % 2 == 0 {
        return 0;
    }
    let rest = &text.as_bytes()[start..];
    if rest.first() == Some(&b'u')
        && rest.len() >= 5
        && rest[1..5].iter().all(u8::is_ascii_hexdigit)
    {
        5
    } else {
        usize::from(!rest.is_empty())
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

fn replace_matches(
    input: &str,
    re: &Regex,
    mut accept: impl FnMut(&str, usize, &regex::Captures<'_>) -> Option<usize>,
    replacement: &str,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last = 0;
    for caps in re.captures_iter(input) {
        let Some(m) = caps.get(0) else { continue };
        let Some(start) = accept(input, m.start(), &caps) else {
            continue;
        };
        if start >= m.end() || start < last {
            continue;
        }
        out.push_str(&input[last..start]);
        out.push_str(replacement);
        last = m.end();
    }
    out.push_str(&input[last..]);
    out
}

/// Scrubs personal details from a log line: email addresses, home folder names and Tamma
/// pairing codes. Code, JSON keys and escapes are left as they are.
///
/// - An email becomes [`EMAIL_REDACTED`]. `git@host` (an SSH remote, not a person) and image
///   scale names such as `icon@2x.png` stay.
/// - `/Users/<name>`, `/home/<name>` and `C:\Users\<name>` become [`HOME_REDACTED`], so
///   `/Users/<name>/Code/app` logs as `~/Code/app`. A URL path such as `site.com/home/about` stays.
/// - A pairing code (`TM-XXXXX-XXXXX`) becomes [`REDACTED`].
pub fn redact_personal(input: &str) -> String {
    let out = replace_matches(
        input,
        email_pattern(),
        |text, start, caps| {
            let start = start + escape_tail(text, start);
            let at = caps.get(0)?.as_str().find('@')? + caps.get(0)?.start();
            let local = text.get(start..at)?;
            let domain = caps.get(1)?.as_str();
            let image_scale = domain.split_once('.').is_some_and(|(scale, _)| {
                scale.len() >= 2
                    && scale.ends_with('x')
                    && scale[..scale.len() - 1].bytes().all(|b| b.is_ascii_digit())
            });
            (!local.is_empty() && local != "git" && !image_scale).then_some(start)
        },
        EMAIL_REDACTED,
    );
    // Windows first, so `C:/Users/<name>` is taken whole rather than from its `/Users`.
    let out = replace_matches(
        &out,
        windows_home_pattern(),
        |_, start, _| Some(start),
        HOME_REDACTED,
    );
    let out = replace_matches(
        &out,
        unix_home_pattern(),
        |text, start, _| (!joined_before(text, start)).then_some(start),
        HOME_REDACTED,
    );
    pairing_code_pattern()
        .replace_all(&out, REDACTED)
        .into_owned()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(prefix: &[&str], body_len: usize) -> String {
        let mut s: String = prefix.concat();
        s.push_str(&"A1b2C3d4".repeat(body_len / 8 + 1)[..body_len]);
        s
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

    #[test]
    fn personal_details_are_scrubbed() {
        let email = ["sam.lee+tamma", "example.org"].join("@");
        // Home paths are built at runtime so no literal one sits in the source.
        let users = "Users";
        let line = format!("signed in as {email}, home /{users}/sam/Code/app");
        assert_eq!(
            redact_personal(&line),
            "signed in as [EMAIL], home ~/Code/app"
        );
        assert_eq!(redact_personal("cwd=/home/sam"), "cwd=~");
        assert_eq!(
            redact_personal(&format!(r"opened C:\{users}\Sam\proj")),
            r"opened ~\proj"
        );
        assert_eq!(redact_personal("d:/users/sam/x"), "~/x");
        assert_eq!(
            redact_personal("pair with TM-7K3QX-M9P2R now"),
            format!("pair with {REDACTED} now")
        );
        assert_eq!(
            redact_personal("code tm-7k3qx-m9p2r"),
            format!("code {REDACTED}")
        );
    }

    #[test]
    fn personal_scrub_leaves_code_and_urls() {
        for kept in [
            "git@github.com:tam-ma/tamma-desktop.git",
            "assets/icon@2x.png and logo@3x.webp",
            "react@18.3.1 and @types/node",
            "https://example.com/home/about",
            "src/home/mod.rs and ./Users/list.tsx",
            "Item-ABCDE-FGHJK and TM-ABCD-EFGHJ",
            "user@localhost",
            "{\"email_count\":3,\"path\":\"~/Code\"}",
        ] {
            assert_eq!(redact_personal(kept), kept);
        }
    }

    #[test]
    fn personal_scrub_keeps_json_valid() {
        let email = ["sam", "example.org"].join("@");
        let users = "Users";
        let value = serde_json::json!({
            "fields": {
                "message": format!("line\n{email}\t/{users}/sam/x\nC:\\{users}\\Sam\\y \u{e9}{email}"),
                "nested": format!("{{\"cwd\":\"/home/sam/w\",\"who\":\"{email}\"}}"),
            }
        });
        let line = value.to_string();
        let out = redact_personal(&line);
        let parsed: serde_json::Value =
            serde_json::from_str(&out).unwrap_or_else(|e| panic!("invalid JSON: {e}\n{out}"));
        assert!(!out.contains("sam"), "{out}");
        assert!(!out.contains("Sam"), "{out}");
        assert_eq!(
            parsed["fields"]["message"],
            "line\n[EMAIL]\t~/x\n~\\y \u{e9}[EMAIL]"
        );
        let nested: serde_json::Value =
            serde_json::from_str(parsed["fields"]["nested"].as_str().unwrap()).unwrap();
        assert_eq!(nested["cwd"], "~/w");
        assert_eq!(nested["who"], "[EMAIL]");
        // An escape such as `\u00e9` right before an address is kept whole.
        let escaped = format!(r#"{{"m":"\u00e9{email}"}}"#);
        let out = redact_personal(&escaped);
        assert_eq!(out, r#"{"m":"\u00e9[EMAIL]"}"#);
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
}
