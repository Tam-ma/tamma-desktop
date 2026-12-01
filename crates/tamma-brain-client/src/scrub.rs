//! The last step before a typed request leaves for Tamma AI.
//!
//! A request is the person's own words, so it is sent (as the title, summary and labels), but two
//! things in it are never needed to plan the work and are not in the published policy:
//!
//! * **credentials** pasted by mistake (provider keys, forge tokens, JWTs, private keys) become
//!   `[REDACTED]`;
//! * **home folders** become `~`, so a pasted path (`<home>/project/src/x.rs` or a Windows
//!   `C:\Users\<name>\…`) keeps its project-relative part but never carries this computer's
//!   user name.
//!
//! Applied while serializing [`crate::protocol::IssueContext`], so every caller (Desktop, CLI,
//! chat) is covered, then clipped back to the server's limits.

use std::sync::OnceLock;

use regex::Regex;

/// What a home folder is shortened to.
pub const HOME: &str = "~";

/// `/Users/<name>`, `/home/<name>` and `X:\Users\<name>` (either slash), at the start of a path.
fn home_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(^|[\s"'`(\[{<=,;:/])((?:[a-z]:)?[/\\](?:users|home)[/\\])[^/\\\s"'`<>|:*?()\[\]{},;]+"#,
        )
        .unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!()))
    })
}

/// This computer's home folder (`HOME`, or `USERPROFILE` on Windows), when it names a real path.
fn local_home() -> Option<String> {
    ["HOME", "USERPROFILE"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|h| h.trim_end_matches(['/', '\\']).to_owned())
        .find(|h| h.len() > 2 && h.contains(['/', '\\']))
}

/// Replaces `home` wherever it is a whole path prefix (followed by a separator or a non-path
/// character), so `/srv/alice` does not shorten `/srv/alicetools`.
fn shorten_home(text: &str, home: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(home) {
        let after = &rest[i + home.len()..];
        let whole = after
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '.' | '_' | '-')));
        out.push_str(&rest[..i]);
        out.push_str(if whole { HOME } else { home });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Scrubs one piece of request text with an explicit home folder (tests) or none.
pub fn scrub_with_home(text: &str, home: Option<&str>) -> String {
    let mut out = tamma_core::redact::redact_known_tokens(text);
    if let Some(home) = home {
        out = shorten_home(&out, home);
    }
    if home_pattern().is_match(&out) {
        out = home_pattern().replace_all(&out, "${1}~").into_owned();
    }
    out
}

/// Scrubs one piece of request text for this computer.
pub fn scrub_request_text(text: &str) -> String {
    scrub_with_home(text, local_home().as_deref())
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Paths are assembled at runtime so the source never holds a real-looking home folder.
    fn mac(name: &str) -> String {
        format!("/{}/{name}", "Users")
    }

    #[test]
    fn home_folders_lose_the_user_name_but_keep_the_project_path() {
        let text = format!(
            "Fix {}/code/app/src/main.rs and `{}\\{}\\acme\\lib.rs` and /{}/{}/w/x.py",
            mac("alice"),
            "C:",
            ["Users", "Bob"].join("\\"),
            "home",
            "carol"
        );
        let out = scrub_with_home(&text, None);
        for name in ["alice", "Bob", "carol"] {
            assert!(!out.contains(name), "{out}");
        }
        assert_eq!(
            out,
            "Fix ~/code/app/src/main.rs and `~\\acme\\lib.rs` and ~/w/x.py"
        );
    }

    #[test]
    fn the_local_home_is_shortened_even_outside_the_usual_places() {
        let home = "/srv/people/dana";
        let out = scrub_with_home(
            "see /srv/people/dana/proj/a.rs, not /srv/people/danabot/b.rs, and /srv/people/dana",
            Some(home),
        );
        assert_eq!(out, "see ~/proj/a.rs, not /srv/people/danabot/b.rs, and ~");
    }

    #[test]
    fn ordinary_words_and_urls_are_untouched() {
        let text =
            "Add users/home pages; see https://example.test/Users/guide and the token refresh flow";
        assert_eq!(scrub_with_home(text, None), text);
    }

    #[test]
    fn pasted_credentials_are_removed() {
        let key = format!(
            "{}{}",
            ["sk", "ant", "api03"].join("-"),
            "-A1b2C3d4A1b2C3d4A1b2C3d4A1b2"
        );
        let out = scrub_with_home(&format!("use key {key} please"), None);
        assert_eq!(out, "use key [REDACTED] please");
    }

    #[test]
    fn clipping_keeps_the_server_limit() {
        let text = format!("{} {}", "x".repeat(10), mac("someone"));
        assert_eq!(scrub_clipped(&text, 12).chars().count(), 12);
        assert_eq!(scrub_clipped("short", 12), "short");
    }
}
