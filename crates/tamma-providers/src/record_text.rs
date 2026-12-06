//! Text a handoff record keeps about what an attempt did: commands, paths, the first line of a
//! tool's output, file names, the branch. All of it goes through [`shown`] before it is stored,
//! so the record (and the next account, and the `continues` event) never carries a credential
//! or a personal detail the attempt saw.
//!
//! Besides the shared scrubs (tokens and `key=value` secrets, home folders and contacts, control
//! and BiDi characters), a command line loses, failing closed:
//! - the user and password of a URL (`https://user:pw@host` → `https://<hidden>@host`);
//! - every value set on the command line (`NAME=value` → `NAME=<hidden>`), whatever the name,
//!   also inside a path (`dir/NAME=value`);
//! - the value of a long option named like a credential or form data (`--password x`,
//!   `--token=x`, `--user x`, `--header x`, `--data-urlencode k=v`), attached or not;
//! - the value of `-u`, `-p`, `-H`, `-a` and `-d` (curl's user, a database password, a header,
//!   redis' password, form data), attached (`-pPW`) or not (`-u user:pw`). Other programs give
//!   those letters other meanings; their value is hidden all the same;
//! - a heredoc's body (only its line count is kept) and a here-string's word (`<<< x`);
//! - what is piped into an option that reads a credential from stdin
//!   (`echo x | docker login --password-stdin`, `echo x | sudo -S ls`).
//!
//! A command a tool ran is kept more strictly still, default deny
//! ([`crate::record_command::shown_command`]); this is for the rest: paths, names, a tool's
//! first output line, the values in a tool input's summary.

use std::sync::OnceLock;

use regex::Regex;
use tamma_core::redact::{redact, redact_personal, strip_control_and_bidi};

/// What a hidden value is shown as.
pub(crate) const HIDDEN: &str = "<hidden>";

/// Short options whose value is hidden.
const SECRET_SHORT: &[char] = &['u', 'p', 'H', 'a', 'd'];

/// Words that make a long option a credential option.
const SECRET_WORDS: &[&str] = &[
    "pass", "secret", "token", "auth", "user", "key", "cred", "cookie", "header", "login",
    "private", "session",
];

/// Words that make a long option's value form data (`--data-urlencode k=v`).
const DATA_WORDS: &[&str] = &["data", "form"];

fn url_userinfo() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b([a-z][a-z0-9+.\-]*://)[^\s/@]+@").expect("constant regex compiles")
    })
}

/// `NAME=value` at the start of a word or of one of its path parts (`a/NAME=value`).
fn assignment() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(^|[/:])([A-Za-z_][A-Za-z0-9_]*)=[^/\s]+").expect("constant regex compiles")
    })
}

fn secret_long(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    SECRET_WORDS.iter().any(|w| name.contains(w))
}

fn data_long(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    DATA_WORDS.iter().any(|w| name.contains(w))
}

/// Whether a field named `name` may hold a credential: the shared sensitive-key rule, or any
/// of [`SECRET_WORDS`] (`auth`, `key`, `session`, `user`, …).
pub(crate) fn is_secret_name(name: &str) -> bool {
    tamma_core::redact::is_sensitive_key(name) || secret_long(name)
}

/// The delimiter of a heredoc a line opens (`<<EOF`, `<<-EOF`, `<< 'EOF'`), not a here-string.
fn heredoc_delimiter(line: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?:^|[^<])<<-?\s*['"]?([A-Za-z_][A-Za-z0-9_]*)['"]?"#)
            .expect("constant regex compiles")
    })
    .captures(line)
    .map(|c| c[1].to_owned())
}

/// Hides what a pipeline feeds an option that reads a credential from stdin
/// (`--password-stdin`, `sudo -S`): every word of the commands before the last `|` ahead of it,
/// past the first program's name.
fn hide_piped_secret(words: &mut [String]) {
    let Some(flag) = words.iter().enumerate().position(|(i, w)| {
        (w.starts_with("--") && w.ends_with("stdin") && secret_long(w))
            || (w == "-S" && i > 0 && words[i - 1] == "sudo")
    }) else {
        return;
    };
    let Some(pipe) = words[..flag].iter().rposition(|w| w == "|") else {
        return;
    };
    let start = words[..pipe]
        .iter()
        .rposition(|w| matches!(w.as_str(), ";" | "&&" | "||"))
        .map_or(0, |i| i + 1);
    for w in &mut words[(start + 1).min(pipe)..pipe] {
        *w = HIDDEN.to_owned();
    }
}

/// A line's words: split on spaces and tabs outside quotes, a quoted part staying in its word
/// (quotes kept), so a quoted value is hidden whole.
fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    for c in line.chars() {
        match quote {
            Some(q) => {
                word.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c == ' ' || c == '\t' => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
                word.push(c);
            }
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// Hides the credentials a command line carries (see the module docs). Words are joined back
/// with one space; line breaks are kept.
fn scrub_command_line(text: &str) -> String {
    let text = url_userinfo().replace_all(text, format!("${{1}}{HIDDEN}@"));
    let all: Vec<&str> = text.split('\n').collect();
    let mut lines = Vec::new();
    let mut at = 0;
    while at < all.len() {
        let line = all[at];
        at += 1;
        let mut hide_next = false;
        let mut words_out = Vec::new();
        for word in words(line) {
            let word = word.as_str();
            if std::mem::take(&mut hide_next) {
                words_out.push(HIDDEN.to_owned());
                continue;
            }
            if word == "<<<" {
                hide_next = true;
                words_out.push(word.to_owned());
                continue;
            }
            if word.starts_with("<<<") {
                words_out.push(format!("<<<{HIDDEN}"));
                continue;
            }
            if let Some(long) = word.strip_prefix("--") {
                match long.split_once('=') {
                    Some((name, _)) if secret_long(name) || data_long(name) => {
                        words_out.push(format!("--{name}={HIDDEN}"));
                    }
                    Some(_) => words_out.push(word.to_owned()),
                    None => {
                        // `--password-stdin` takes no value: what it reads comes down the pipe.
                        hide_next =
                            (secret_long(long) && !long.ends_with("stdin")) || data_long(long);
                        words_out.push(word.to_owned());
                    }
                }
                continue;
            }
            if let Some(short) = word.strip_prefix('-') {
                let mut chars = short.chars();
                if let Some(letter) = chars.next().filter(|c| SECRET_SHORT.contains(c)) {
                    if chars.as_str().is_empty() {
                        hide_next = true;
                        words_out.push(word.to_owned());
                    } else {
                        words_out.push(format!("-{letter}{HIDDEN}"));
                    }
                    continue;
                }
            }
            words_out.push(
                assignment()
                    .replace_all(word, format!("${{1}}${{2}}={HIDDEN}"))
                    .into_owned(),
            );
        }
        hide_piped_secret(&mut words_out);
        lines.push(words_out.join(" "));
        // A heredoc's body is content the command was given: only its size is kept.
        if let Some(delim) = heredoc_delimiter(line) {
            let body = all[at..]
                .iter()
                .position(|l| l.trim() == delim)
                .unwrap_or(all.len() - at);
            lines.push(format!("<heredoc: {body} line(s) hidden>"));
            at += body;
            if at < all.len() {
                lines.push(delim);
                at += 1;
            }
        }
    }
    lines.join("\n")
}

/// Clips `text` to `max` characters on a character boundary, marking a cut with `…`.
pub(crate) fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `text` as a handoff record may keep it: credentials and personal details removed (see the
/// module docs), control characters stripped, line breaks shown as ` ⏎ `, at most `max`
/// characters.
pub(crate) fn shown(text: &str, max: usize) -> String {
    let clean = strip_control_and_bidi(text.trim());
    let scrubbed = scrub_command_line(&clean);
    let redacted = redact(&scrubbed);
    let personal = redact_personal(&redacted);
    let one_line = personal
        .split('\n')
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ⏎ ");
    clip_chars(&one_line, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dummy secret built at run time, so no literal credential sits in the source.
    fn secret(tag: &str) -> String {
        format!("{tag}{}", "Zq7".repeat(5))
    }

    #[test]
    fn a_command_line_keeps_no_credential_in_any_of_its_usual_forms() {
        let fake = secret("pw");
        let home = dirs_home();
        let cases = [
            (
                format!("git clone https://bot:{fake}@example.com/r.git"),
                "git clone https://<hidden>@example.com/r.git",
            ),
            (
                // curl's user flag, put together at run time like the value.
                format!(
                    "curl {} admin:{fake} https://example.com",
                    ["-", "u"].concat()
                ),
                "curl -u <hidden> https://example.com",
            ),
            (format!("mysql -p{fake} -h db"), "mysql -p<hidden> -h db"),
            (
                format!("psql --password {fake} app"),
                "psql --password <hidden> app",
            ),
            // Hidden here, then marked by the shared token scrub.
            (
                format!("tool --token={fake} run"),
                "tool --token=[REDACTED] run",
            ),
            (
                format!("cat scratch/NPM_AUTH={fake}/x"),
                "cat scratch/NPM_AUTH=<hidden>/x",
            ),
            (
                format!("NPM_AUTH={fake} npm publish"),
                "NPM_AUTH=<hidden> npm publish",
            ),
            (
                format!("curl -H 'X-Api: {fake}' https://example.com"),
                "curl -H <hidden> https://example.com",
            ),
            (
                format!("redis-cli -a \"{fake} x\" ping"),
                "redis-cli -a <hidden> ping",
            ),
            (
                format!("cat > .env <<'EOF'\nDB={fake}\nmore {fake}\nEOF\ncargo test"),
                "cat > .env <<'EOF' ⏎ <heredoc: 2 line(s) hidden> ⏎ EOF ⏎ cargo test",
            ),
            (
                format!("mysql app <<< \"{fake}\""),
                "mysql app <<< <hidden>",
            ),
            (
                format!("echo {fake} | docker login --password-stdin -u bot"),
                "echo <hidden> | docker login --password-stdin -u <hidden>",
            ),
            (
                format!("curl --data-urlencode 'pw={fake}' -d k={fake} https://x.example"),
                "curl --data-urlencode <hidden> -d <hidden> https://x.example",
            ),
            (
                format!("echo {fake} | sudo -S ls"),
                "echo <hidden> | sudo -S ls",
            ),
        ];
        for (i, (command, want)) in cases.iter().enumerate() {
            let got = shown(command, 500);
            assert!(
                !got.contains(&fake),
                "case {i}: the dummy value is still there"
            );
            assert!(got == *want, "case {i}: not shown as {want:?}");
            // A command a tool ran is kept default deny: no dummy value there either.
            let command_line = crate::record_command::shown_command(command, 500);
            assert!(
                !command_line.contains(&fake),
                "case {i}: the dummy value is in the command as recorded"
            );
        }
        // A home folder becomes `~`.
        if let Some(home) = home {
            let got = shown(&format!("cat {home}/notes/plan.md"), 500);
            assert!(!got.contains(&home), "the home folder is still there");
        }
    }

    #[test]
    fn plain_commands_and_paths_stay_readable() {
        // `-p` names a package here; its value is hidden all the same (failing closed).
        assert_eq!(
            shown("cargo test -p tamma-core --lib", 500),
            "cargo test -p <hidden> --lib"
        );
        assert_eq!(shown("git status --short", 500), "git status --short");
        assert_eq!(shown("src/lib.rs", 500), "src/lib.rs");
        assert_eq!(
            shown("echo one\necho two", 500),
            "echo one ⏎ echo two",
            "lines are joined, none dropped"
        );
        // A Windows path keeps its backslashes, so the home scrub still finds the user's home.
        let user = ["al", "ice"].concat();
        let got = shown(&format!("C:\\Users\\{user}\\x.exe --help"), 500);
        assert!(got.contains('\\'), "the separators are kept");
        assert!(
            !got.contains(&user),
            "a Windows home's user name is still there"
        );
        let long = "x".repeat(50);
        assert_eq!(shown(&long, 10).chars().count(), 10);
    }

    fn dirs_home() -> Option<String> {
        std::env::var("HOME").ok().filter(|h| h.len() > 1)
    }
}
