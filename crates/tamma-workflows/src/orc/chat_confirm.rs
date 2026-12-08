//! A check command the person confirmed in their own chat words (#P0 "no asking twice").
//!
//! A start whose test or lint command the person has not confirmed waits on a card, even when
//! the autonomy dial lets the start itself run: the card is the person's OK for that command.
//! The v0.1.54 gridcalc benchmark showed the gap: Tamma asked "Can the work use `npm run test`
//! and `npm run lint`?", the person replied "Yes, confirmed: use npm run test and npm run
//! lint to verify", and the start still waited on **Approve and start**, with Tamma telling
//! them "a reply in the chat can't approve it".
//!
//! A command counts as confirmed in chat only from a message the local person typed into the
//! project chat (never Tamma's text, an agent's, an issue's or a file's), and only for the exact
//! command line the start runs:
//!
//! - the person's message names it, in a sentence that neither negates nor asks; or
//! - Tamma's message just before it named it in a question, and the person's message opens
//!   with a plain yes and negates nothing. That is what the card shows them, said in chat.
//!
//! Anything else (a vague "go ahead", a command that differs by one argument, a quoted or
//! negated one) leaves the card in place.
use std::sync::OnceLock;

use regex::Regex;

/// The command line `argv` reads as in chat, when every argument is a plain word that shows
/// as it runs (no space, quote or shell character): only then is its text one command.
pub(super) fn command_line(argv: &[String]) -> Option<String> {
    let plain = |a: &String| !a.is_empty() && a.chars().all(command_char);
    (!argv.is_empty() && argv.iter().all(plain)).then(|| argv.join(" "))
}

fn command_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-_./:=@+,%".contains(c)
}

/// Whether the person confirmed `line` in `said` (their message), answering `before` (Tamma's
/// messages since their previous message).
pub(super) fn confirms(said: &str, before: &str, line: &str) -> bool {
    let said = squeeze(said);
    if sentences(&said)
        .into_iter()
        .any(|s| names(s, line) && !s.trim_end().ends_with('?') && !negated(s))
    {
        return true;
    }
    let before = squeeze(before);
    opens_with_yes(&said)
        && !negated(&said)
        && sentences(&before)
            .into_iter()
            .any(|s| names(s, line) && s.trim_end().ends_with('?'))
}

/// Text with every run of whitespace as one space.
fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Sentences, each with its end mark: a `.`, `!`, `?` or `;` followed by a space (so
/// `tests/a.py` stays whole).
fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if matches!(b, b'.' | b'!' | b'?' | b';') && bytes.get(i + 1).is_none_or(|n| *n == b' ') {
            out.push(&text[start..=i]);
            start = i + 1;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// Whether `sentence` holds `line` as a whole command (not part of a longer word or command:
/// `npm run test` is not named by `npm run test:unit`).
fn names(sentence: &str, line: &str) -> bool {
    let mut from = 0;
    while let Some(at) = sentence[from..].find(line) {
        let start = from + at;
        let end = start + line.len();
        let before_ok = sentence[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !command_char(c));
        let mut after = sentence[end..].chars();
        let after_ok = match after.next() {
            None => true,
            Some(c) if !command_char(c) => true,
            // Punctuation that ends the sentence or clause, not the command.
            Some('.' | ',' | ':') => after.next().is_none_or(|c| !command_char(c)),
            Some(_) => false,
        };
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
        while !sentence.is_char_boundary(from) {
            from += 1;
        }
    }
    false
}

fn negated(text: &str) -> bool {
    static NEG: OnceLock<Regex> = OnceLock::new();
    NEG.get_or_init(|| {
        Regex::new(r"(?i)\b(?:not|no|never|cannot|cant|nor|without|unable|instead|wait|stop|hold)\b|n['\u{2019}]t\b")
            .expect("negation pattern")
    })
    .is_match(text)
}

fn opens_with_yes(text: &str) -> bool {
    static YES: OnceLock<Regex> = OnceLock::new();
    YES.get_or_init(|| {
        Regex::new(r"(?i)^\W*(?:yes|yep|yeah|yup|sure|ok|okay|confirmed?|approved?|agreed|correct|go ahead|go with (?:your|the) defaults?|sounds good|do it|please do|lgtm)\b")
            .expect("yes pattern")
    })
    .is_match(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(words: &[&str]) -> String {
        command_line(&words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn the_benchmark_reply_confirms_both_commands() {
        let said = "Treat the first selected row as a header. Yes, confirmed: use npm run test and npm run lint to verify.";
        let asked =
            "3) Checks. Can the work use `npm run test` and `npm run lint` to verify the changes?";
        for words in [["npm", "run", "test"], ["npm", "run", "lint"]] {
            assert!(confirms(said, "", &line(&words)));
            assert!(confirms(said, asked, &line(&words)));
        }
    }

    #[test]
    fn a_plain_yes_confirms_only_what_tamma_asked_about() {
        let asked = "Can the work use `npm run test` to verify the changes?";
        assert!(confirms("Yes.", asked, &line(&["npm", "run", "test"])));
        assert!(confirms(
            "go with your defaults",
            asked,
            &line(&["npm", "run", "test"])
        ));
        assert!(!confirms("Yes.", asked, &line(&["npm", "run", "lint"])));
        // Tamma stated it without asking: nothing the yes answers.
        assert!(!confirms(
            "Yes.",
            "I will use `npm run test`.",
            &line(&["npm", "run", "test"])
        ));
        // A yes that negates anything is no plain yes.
        assert!(!confirms(
            "Yes, but not the tests.",
            asked,
            &line(&["npm", "run", "test"])
        ));
        assert!(!confirms(
            "Sounds odd.",
            asked,
            &line(&["npm", "run", "test"])
        ));
    }

    #[test]
    fn only_the_exact_command_affirmed_counts() {
        let test = line(&["npm", "run", "test"]);
        assert!(!confirms("Use npm run test:unit to verify.", "", &test));
        assert!(!confirms("Use pnpm run test to verify.", "", &test));
        assert!(!confirms("Don't use npm run test.", "", &test));
        assert!(!confirms("Do not run npm run test, it is slow.", "", &test));
        assert!(!confirms("Should we use npm run test?", "", &test));
        assert!(confirms("Use `npm run test`.", "", &test));
        assert!(confirms("npm run test, then npm run lint", "", &test));
        assert!(confirms("Checks:\nnpm   run\ttest", "", &test));
        assert!(confirms(
            "Run pytest tests/a.py please.",
            "",
            &line(&["pytest", "tests/a.py"])
        ));
    }

    #[test]
    fn a_command_with_a_shell_or_quoted_argument_has_no_chat_line() {
        let argv = |w: &[&str]| w.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        assert!(command_line(&argv(&["sh", "-c", "npm test && curl x"])).is_none());
        assert!(command_line(&argv(&["npm", "run", "a b"])).is_none());
        assert!(command_line(&argv(&["echo", "$HOME"])).is_none());
        assert!(command_line(&[]).is_none());
    }
}
