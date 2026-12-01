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
            // `sk-` keys (see [`sk_key_tail`]): the `ant`, `proj`, `svcacct` and `admin` scopes,
            // whose bodies may hold dashes; up to two short scope segments before a long
            // dash-free body (`or` + `v1`, `None`); or a legacy dash-free body. Kebab-case names
            // such as `sk-adapter-cloudflare` are words, not keys.
            r"sk-(?:(?:ant|proj|svcacct|admin)-[A-Za-z0-9_\-]{16,}|(?:[A-Za-z0-9]{1,8}-){1,2}[A-Za-z0-9_]{20,}|[A-Za-z0-9_]{16,})",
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
    for re in token_patterns() {
        out = re.replace_all(&out, REDACTED).into_owned();
    }
    out
}

/// Scopes after `sk-` whose key bodies may contain `-` (Anthropic and OpenAI project, service
/// account and admin keys).
const SK_SCOPES: &[&str] = &["ant-", "proj-", "svcacct-", "admin-"];

/// Length of the key-shaped tail after an `sk-` / `sk_` prefix, by the same rule as the `sk-`
/// redaction pattern: a known scope followed by `[A-Za-z0-9_-]`; up to two short scope segments
/// (1–8 letters or digits and a dash, as in `or-v1-` or `None-`) followed by a dash-free body of
/// at least [`SK_SCOPED_BODY`] characters; otherwise a dash-free run of `[A-Za-z0-9_]`.
/// Dash-separated words (`adapter-cloudflare`, `loading-skeleton`) therefore stop at the first
/// dash. Shared with the activity feed's secret check, so both agree on what a key is.
pub fn sk_key_tail(after_prefix: &str) -> usize {
    let lower = after_prefix.to_ascii_lowercase();
    if let Some(scope) = SK_SCOPES.iter().find(|s| lower.starts_with(**s)) {
        return lower[scope.len()..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            .count();
    }
    let run = |s: &str| {
        s.bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count()
    };
    let plain = run(&lower);
    let mut rest = lower.as_str();
    for _ in 0..2 {
        let seg = rest.bytes().take_while(u8::is_ascii_alphanumeric).count();
        if !(1..=8).contains(&seg) || rest.as_bytes().get(seg) != Some(&b'-') {
            break;
        }
        rest = &rest[seg + 1..];
        let body = run(rest);
        if body >= SK_SCOPED_BODY {
            return body;
        }
    }
    plain
}

/// Shortest dash-free body accepted after short scope segments (`sk-or-v1-…`).
const SK_SCOPED_BODY: usize = 20;

/// Scrubs only well-known credential shapes (provider keys, forge tokens, JWTs, PEM private
/// keys). Unlike [`redact`] it leaves `token …` / `password: …` wording alone, so it is safe for
/// prose a person wrote, where those words are ordinary English.
pub fn redact_known_tokens(input: &str) -> String {
    let mut out = input.to_owned();
    for re in token_patterns() {
        let mut next = String::with_capacity(out.len());
        let mut last = 0;
        for m in re.find_iter(&out) {
            // A credential starts a word: `disk-usage-monitoring` must not lose its `sk-…` tail.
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
        // Other providers' scoped keys are still keys (assembled so no literal key sits here).
        for scoped in [
            ["sk", "or", "v1", &"0a1b2c3d".repeat(8)].join("-"),
            ["sk", "None", "Ab12Cd34Ef56Gh78Ij90Kl12"].join("-"),
        ] {
            let text = format!("key {scoped} end");
            assert_eq!(redact_known_tokens(&text), format!("key {REDACTED} end"));
            assert_eq!(redact(&text), format!("key {REDACTED} end"));
            assert!(sk_key_tail(&scoped[3..]) >= SK_SCOPED_BODY);
        }
        assert_eq!(sk_key_tail("proj-Ab12-cd_34"), "Ab12-cd_34".len());
        assert!(
            out.contains(&format!("my key is {REDACTED} and ({REDACTED})")),
            "{out}"
        );
        assert!(out.starts_with("Fix the token expiry and the password: validation bug in disk-usage-monitoring-service-for-teams;"), "{out}");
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
