//! Telemetry hygiene: credential stripping for URLs, header masking, sensitive form-field
//! detection and console-text scrubbing. Everything that leaves a broker as telemetry or audit
//! metadata passes through here.

/// Replacement for masked values.
pub const MASK: &str = "[REDACTED]";

/// Query / form parameter names whose values are credentials or one-time codes.
const SENSITIVE_PARAMS: &[&str] = &[
    "access_token",
    "api_key",
    "apikey",
    "auth",
    "authorization",
    "client_secret",
    "code",
    "credential",
    "id_token",
    "jwt",
    "key",
    "otp",
    "pass",
    "passwd",
    "password",
    "pwd",
    "refresh_token",
    "secret",
    "session",
    "sessionid",
    "sig",
    "signature",
    "tamma_preview",
    "token",
    "x-amz-signature",
    "x-amz-credential",
];

/// Header names whose values are never exported.
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "cookie",
    "proxy-authorization",
    "set-cookie",
    "x-api-key",
    "x-tamma-preview",
    "x-auth-token",
    "x-csrf-token",
    "x-xsrf-token",
];

fn is_sensitive_param(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SENSITIVE_PARAMS.contains(&lower.as_str())
        || lower.ends_with("_token")
        || lower.ends_with("_secret")
        || lower.ends_with("password")
}

/// Removes `user:pass@` userinfo and masks sensitive query / fragment parameters.
pub fn strip_url_credentials(url: &str) -> String {
    let (scheme, rest) = match url.find("://") {
        Some(i) => (&url[..i + 3], &url[i + 3..]),
        None => ("", url),
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let host = match authority.rfind('@') {
        Some(i) if !scheme.is_empty() => &authority[i + 1..],
        _ => authority,
    };
    let (path_query, fragment) = match tail.find('#') {
        Some(i) => (&tail[..i], Some(&tail[i + 1..])),
        None => (tail, None),
    };
    let (path, query) = match path_query.find('?') {
        Some(i) => (&path_query[..i], Some(&path_query[i + 1..])),
        None => (path_query, None),
    };
    let mut out = String::with_capacity(url.len());
    out.push_str(scheme);
    out.push_str(host);
    out.push_str(path);
    if let Some(q) = query {
        out.push('?');
        out.push_str(&mask_params(q));
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(&mask_params(f));
    }
    out
}

fn mask_params(raw: &str) -> String {
    raw.split('&')
        .map(|pair| match pair.split_once('=') {
            Some((name, _)) if is_sensitive_param(name) => format!("{name}={MASK}"),
            _ => pair.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Masks sensitive header values (names are kept so the shape of traffic stays visible).
pub fn redact_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            let lower = name.to_ascii_lowercase();
            if SENSITIVE_HEADERS.contains(&lower.as_str()) {
                (name.clone(), MASK.to_owned())
            } else {
                (name.clone(), value.clone())
            }
        })
        .collect()
}

/// Scrubs bearer credentials and `name=value` credential pairs out of free text (console
/// messages, diagnostics).
pub fn scrub_text(text: &str) -> String {
    let mut out = Vec::new();
    let mut mask_next = false;
    for word in text.split(' ') {
        if mask_next {
            out.push(MASK.to_owned());
            mask_next = false;
            continue;
        }
        if word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic") {
            mask_next = true;
            out.push(word.to_owned());
            continue;
        }
        match word.split_once(['=', ':']) {
            Some((name, value)) if !value.is_empty() && is_sensitive_param(name) => {
                let sep = if word.contains('=') { '=' } else { ':' };
                out.push(format!("{name}{sep}{MASK}"));
            }
            _ => out.push(word.to_owned()),
        }
    }
    out.join(" ")
}

/// Does this form control hold a credential or payment secret?
pub fn is_sensitive_field(
    input_type: Option<&str>,
    name: &str,
    autocomplete: Option<&str>,
) -> bool {
    if input_type.is_some_and(|t| t.eq_ignore_ascii_case("password")) {
        return true;
    }
    if autocomplete.is_some_and(|a| {
        let a = a.to_ascii_lowercase();
        a.contains("password") || a.starts_with("cc-") || a == "one-time-code"
    }) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    [
        "password",
        "passcode",
        "cvv",
        "cvc",
        "card-number",
        "cardnumber",
        "otp",
        "pin",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_userinfo_and_sensitive_params() {
        let url = "https://user:pw@example.test/cb?code=abc&state=x&access_token=zz#id_token=q";
        let clean = strip_url_credentials(url);
        assert_eq!(
            clean,
            "https://example.test/cb?code=[REDACTED]&state=x&access_token=[REDACTED]#id_token=[REDACTED]"
        );
        assert_eq!(strip_url_credentials("about:blank"), "about:blank");
        // The screen check's preview secret, by its old query name.
        assert_eq!(
            strip_url_credentials("http://127.0.0.1:5000/?tamma_preview=abc"),
            "http://127.0.0.1:5000/?tamma_preview=[REDACTED]"
        );
    }

    #[test]
    fn masks_headers_and_text() {
        let h = redact_headers(&[
            ("Cookie".into(), "sid=1".into()),
            ("Accept".into(), "*/*".into()),
            ("X-Tamma-Preview".into(), "abc".into()),
        ]);
        assert_eq!(h[0].1, MASK);
        assert_eq!(h[1].1, "*/*");
        assert_eq!(h[2].1, MASK);
        assert_eq!(
            scrub_text("auth Bearer abc.def ok session=xyz"),
            "auth Bearer [REDACTED] ok session=[REDACTED]"
        );
    }

    #[test]
    fn detects_sensitive_fields() {
        assert!(is_sensitive_field(Some("password"), "x", None));
        assert!(is_sensitive_field(None, "x", Some("cc-number")));
        assert!(is_sensitive_field(None, "card-number", None));
        assert!(!is_sensitive_field(Some("text"), "email", Some("email")));
    }
}
