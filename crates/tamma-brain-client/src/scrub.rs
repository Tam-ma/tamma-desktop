//! The last step before a typed request leaves for Tamma AI.
//!
//! A request is the person's own words, so it is sent (as the title, summary and labels), but
//! some things in it are never needed to plan the work and are not in the published policy:
//!
//! * **credentials** pasted by mistake (provider keys, forge tokens, JWTs, private keys) become
//!   `[REDACTED]`;
//! * **home folders** become `~` ([`tamma_core::homes`]), so a pasted path keeps its
//!   project-relative part but never carries this computer's user name;
//! * **email addresses** become `[EMAIL]` and **pairing codes and links** `[REDACTED]`
//!   ([`tamma_core::redact::redact_contacts`]).
//!
//! [`split_request`] scrubs a whole request before cutting it into title and summary, so nothing
//! can slip through by straddling the cut. [`crate::protocol::IssueContext`] scrubs each field
//! again while serializing, so every caller (Desktop, CLI, chat, schedules) is covered.

use tamma_core::homes::{Homes, Rules};
use tamma_core::redact::{redact_contacts, redact_known_tokens};

use crate::protocol::limits;

pub use tamma_core::homes::HOME;

/// Scrubs one piece of request text against the given local home folders (tests pass their own).
pub fn scrub_with_homes(text: &str, homes: &[&str]) -> String {
    scrub(text, &Homes::new(homes))
}

fn scrub(text: &str, homes: &Homes) -> String {
    let out = redact_known_tokens(text);
    let out = homes.scrub(&out, Rules::Request);
    redact_contacts(&out).into_owned()
}

/// Scrubs one piece of request text for this computer.
pub fn scrub_request_text(text: &str) -> String {
    scrub(text, Homes::local())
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

    #[test]
    fn emails_and_pairing_codes_never_reach_tamma_ai() {
        let email = ["dana", "example.org"].join("@");
        let text = format!("ask {email} for code TM-7K3QX-M9P2R");
        assert_eq!(
            scrub_with_homes(&text, &[]),
            "ask [EMAIL] for code [REDACTED]"
        );
    }
}
