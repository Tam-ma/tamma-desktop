//! Text a handoff record keeps about what an attempt did: commands, paths, the first line of a
//! tool's output, file names, the branch. All of it goes through [`shown`] before it is stored,
//! so the record (and the next account, and the `continues` event) never carries a credential
//! or a personal detail the attempt saw.
//!
//! Besides the shared scrubs (tokens and `key=value` secrets, home folders and contacts), a
//! command line loses, failing closed:
//! - every word holding a control or BiDi character, whole (`--token=\rx`, `A=\u{200e}x`);
//! - the user and password of a URL (`https://user:pw@host` → `https://<hidden>@host`);
//! - every value set on the command line (`NAME=value` → `NAME=<hidden>`), whatever the name,
//!   also inside a path (`dir/NAME=value`);
//! - the value of a long option named like a credential or form data (`--password x`,
//!   `--token=x`, `--user x`, `--header x`, `--data-urlencode k=v`), attached or not;
//! - the value of `-u`, `-p`, `-H`, `-a` and `-d` (curl's user, a database password, a header,
//!   redis' password, form data), attached (`-pPW`) or not (`-u user:pw`). Other programs give
//!   those letters other meanings; their value is hidden all the same;
//! - a heredoc's body (only its line count is kept) and a here-string's word (`<<< x`);
//! - every word after a `\` before a CRLF: the shell reads no continuation there, so what it
//!   runs isn't what was written (`curl -u \` CRLF `pw` runs `pw`);
//! - what is piped into an option that reads a credential from stdin
//!   (`echo x | docker login --password-stdin`, `echo x | sudo -S ls`), across line breaks,
//!   blank lines and comment lines.
//!
//! A word that is one quoted part is read as what it quotes (`"--password" x`, `"session=x"`).
//! These are blacklist scrubs, so they find only these forms: a quoted part that spans lines is
//! read line by line, and a value only some option or program treats as secret is not hidden.
//! A command a tool ran is kept default deny instead
//! ([`crate::record_command::shown_command`]); this is for the rest: paths, names, a tool's
//! first output line, the values in a tool input's summary.

use std::sync::OnceLock;

use regex::Regex;
use tamma_core::redact::{redact, redact_personal};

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
        // `scheme://` (any text before it), a bare `//`, or JSON's `\/\/`, then up to the
        // authority's last `@`: a password may hold one.
        Regex::new(r"(?i)([a-z][a-z0-9+.\-]*:)?(//|\\/\\/)[^\s/]+@")
            .expect("constant regex compiles")
    })
}

/// `NAME=value` at the start of a word or of one of its path parts (`a/NAME=value`): the value
/// runs to the end of the shell word, quotes and escapes included (`FOO="a/b c"`, `FOO=a\ b`).
fn assignment() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(^|[/:])([A-Za-z_][A-Za-z0-9_]*)=.+").expect("constant regex compiles")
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

/// A heredoc delimiter no line matches (a line holds no newline).
const NO_LINE: &str = "\n";

/// The heredocs a line opens (`<<EOF`, `<<-EOF`, `<< 'EOF'`, several on one line: `3<<A 4<<B`),
/// in order, not here-strings: for each, the line that ends it and whether `<<-` opened it (its
/// lines lose their leading tabs). A control or BiDi character after the delimiter is part of
/// it, as in the shell, so only a line holding it too ends the body. A delimiter the shell's
/// reading can't be told from (a backslash, a `$`, quotes inside it) is ended by no line: the
/// rest is body (fail closed).
fn heredocs(line: &str) -> Vec<Heredoc> {
    heredocs_in(line, true)
}

/// [`heredocs`] on `text`, which starts the line when `line_start`; otherwise its first
/// character is the one before any `<<` it may hold, so a `<<<` cut in two is not read as `<<`.
fn heredocs_in(text: &str, line_start: bool) -> Vec<Heredoc> {
    static OPENER: OnceLock<Regex> = OnceLock::new();
    // The delimiter ends at a space, a tab or an operator, as in the shell; any other blank (a
    // no-break space) or a control character is part of it.
    let opener = OPENER.get_or_init(|| {
        Regex::new(r"^<<(-?)[ \t]*([^ \t\n<>|;&()]+)").expect("constant regex compiles")
    });
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut i = if line_start { 0 } else { 1 };
    while i + 1 < bytes.len() {
        // A `<<` (in `<<<`, a here-string, the `<` after it starts no delimiter).
        if !(bytes[i] == b'<' && bytes[i + 1] == b'<') {
            i += 1;
            continue;
        }
        let Some(caps) = opener.captures(&text[i..]) else {
            i += 2;
            continue;
        };
        found.push(delimiter(&caps[2], !caps[1].is_empty()));
        i += caps[0].len();
    }
    found
}

/// A heredoc a line opens: the line that ends it, whether `<<-` opened it (its lines lose their
/// leading tabs), and whether its body reads `\` (an unquoted delimiter: a body line ending in
/// an odd run of `\` goes on into the next; see [`body_lines`]).
struct Heredoc {
    delim: String,
    tabs: bool,
    joins: bool,
}

/// The heredoc opened with `raw` as its delimiter word.
fn delimiter(raw: &str, tabs: bool) -> Heredoc {
    let special = |t: &str| t.contains(['\'', '"', '\\', '$']);
    let quoted = raw.len() >= 2
        && (raw.starts_with('\'') && raw.ends_with('\'')
            || raw.starts_with('"') && raw.ends_with('"'));
    let (delim, joins) = if quoted && !special(&raw[1..raw.len() - 1]) {
        (raw[1..raw.len() - 1].to_owned(), false)
    } else if special(raw) {
        (NO_LINE.to_owned(), false)
    } else {
        (raw.to_owned(), true)
    };
    Heredoc { delim, tabs, joins }
}

/// A control character (other than a tab; lines are split first) or a BiDi control: a word holding one
/// is never shown, since splitting or dropping it would read the word differently from the shell.
fn hidden_char(c: char) -> bool {
    let bidi = matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    bidi || c.is_control() && c != '\t'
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
    // Inside `$'…'` a backslash escapes too, even a quote.
    let mut ansi = false;
    // The character before was an escaping backslash: this one is literal.
    let mut escaped = false;
    for c in line.chars() {
        if std::mem::take(&mut escaped) {
            word.push(c);
            continue;
        }
        match quote {
            Some(q) => {
                word.push(c);
                if c == '\\' && (q == '"' || ansi) {
                    escaped = true;
                } else if c == q {
                    quote = None;
                    ansi = false;
                }
            }
            None if c == ' ' || c == '\t' => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            None => {
                if c == '\\' {
                    escaped = true;
                } else if c == '\'' || c == '"' {
                    ansi = c == '\'' && word.ends_with('$');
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

/// `word` without the quotes around it when it is one quoted part (`"x"`, `'x'`).
fn unquoted(word: &str) -> &str {
    let quoted = word.len() >= 2
        && (word.starts_with('"') && word.ends_with('"')
            || word.starts_with('\'') && word.ends_with('\''));
    if quoted {
        &word[1..word.len() - 1]
    } else {
        word
    }
}

/// Hides the credentials a command line carries (see the module docs). Words are joined back
/// with one space; line breaks are kept.
fn scrub_command_line(text: &str) -> String {
    let text = url_userinfo().replace_all(text, format!("${{1}}${{2}}{HIDDEN}@"));
    let all: Vec<&str> = text.split('\n').collect();
    let mut lines = Vec::new();
    let mut at = 0;
    while at < all.len() {
        // One command line as the shell reads it: a line ending in a continuation (`\`) or in
        // `|`, `&&` or `||` goes on into the next, so an option and its value, or a pipe and
        // what it feeds, are read together.
        let mut joined = all[at].to_owned();
        at += 1;
        // Each decision reads only the newly joined line, keeping the join linear in the input.
        // A line that opens a heredoc is followed by its body, never by more of the command. A
        // `<<` split over the join starts at most one character before it (a `<<` ending the
        // earlier text opened a heredoc there, `<<\`), so the search starts two characters
        // back: that `<<` and the character before it.
        let mut opens_heredoc = !heredocs(&joined).is_empty();
        let mut piped = false;
        let mut word_goes_on = ends_in_continuation(&joined, &mut piped);
        while at < all.len() && !opens_heredoc && (word_goes_on || piped) {
            if word_goes_on {
                // The shell drops `\` and the line break: the two halves are one word.
                joined.pop();
            } else if all[at].trim_start().starts_with('#') {
                // A comment line after a pipe: the shell reads on past it.
                at += 1;
                continue;
            } else {
                // Blanks before the line break (a CRLF's `\r`) are not a word.
                joined.truncate(joined.trim_end().len());
                joined.push(' ');
            }
            let mut from = joined.len().saturating_sub(2);
            while !joined.is_char_boundary(from) {
                from -= 1;
            }
            joined.push_str(all[at]);
            word_goes_on = ends_in_continuation(all[at], &mut piped);
            at += 1;
            opens_heredoc = !heredocs_in(&joined[from..], from == 0).is_empty();
        }
        let line = joined.as_str();
        let mut hide_next = false;
        let mut words_out = Vec::new();
        for written in words(line) {
            let word = written.as_str();
            if std::mem::take(&mut hide_next) {
                words_out.push(HIDDEN.to_owned());
                continue;
            }
            // A quoted word is read as what it quotes: `"--password" x`, `"session=x"`.
            let word = unquoted(word);
            if word.chars().any(hidden_char) {
                // It may be an option or a key whose value follows (`--password\x0b x`): that
                // goes too.
                hide_next = true;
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
            let scrubbed = assignment().replace_all(word, format!("${{1}}${{2}}={HIDDEN}"));
            // Nothing hidden: the word as written, quotes and all.
            words_out.push(if scrubbed == word {
                written.clone()
            } else {
                scrubbed.into_owned()
            });
        }
        hide_piped_secret(&mut words_out);
        lines.push(words_out.join(" "));
        // A heredoc's body is content the command was given: only its size is kept. The bodies
        // of a line's heredocs follow it in order.
        for Heredoc { delim, tabs, joins } in heredocs(line) {
            let body = body_lines(&all[at..], &delim, tabs, joins);
            lines.push(format!("<heredoc: {body} line(s) hidden>"));
            at += body;
            if at < all.len() {
                // A delimiter holding a control or BiDi character is never shown raw.
                lines.push(if delim.chars().any(hidden_char) {
                    HIDDEN.to_owned()
                } else {
                    delim
                });
                at += 1;
            }
        }
    }
    lines.join("\n")
}

/// How many of `lines` are a heredoc's body: up to the first that is exactly its delimiter
/// (`<<-`: after leading tabs), else all of them. With `joins` (an unquoted delimiter) a line
/// ending in an odd run of `\` goes on into the next, and the joined line is what is compared.
/// Lines that join into the delimiter (`EO\⏎F`) end the body in bash and zsh but not in dash:
/// where it ends can't be told, so it runs to the end.
fn body_lines(lines: &[&str], delim: &str, tabs: bool, joins: bool) -> usize {
    let mut joined = String::new();
    let mut continued = false;
    for (n, line) in lines.iter().enumerate() {
        // `<<-` drops leading tabs where a line starts, not after a join.
        let line = if tabs && !continued {
            line.trim_start_matches('\t')
        } else {
            line
        };
        if joins && odd_backslashes(line) {
            joined.push_str(&line[..line.len() - 1]);
            continued = true;
            continue;
        }
        joined.push_str(line);
        if joined == delim {
            return if continued { lines.len() } else { n };
        }
        joined.clear();
        continued = false;
    }
    lines.len()
}

/// Whether a line, joined onto a command, makes it go on into the next line: it ends in an
/// unescaped `\` (returned: the word goes on), or, with `piped` set, in `|`, `&&` or `||`. A
/// line with nothing else on it leaves `piped` as it was (the shell reads on past blank lines
/// after a pipe), so only `line` is read, never the text joined before it.
fn ends_in_continuation(line: &str, piped: &mut bool) -> bool {
    let word_goes_on = odd_backslashes(line);
    let rest = line[..line.len() - usize::from(word_goes_on)].trim_end();
    if !rest.is_empty() {
        *piped = rest.ends_with('|') || rest.ends_with("&&");
    }
    word_goes_on
}

/// Whether a line ends in an odd run of `\` (the last one escapes the line break).
fn odd_backslashes(line: &str) -> bool {
    (line.len() - line.trim_end_matches('\\').len()) % 2 == 1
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
/// module docs), line breaks shown as ` ⏎ `, at most `max` characters.
pub(crate) fn shown(text: &str, max: usize) -> String {
    // A `\r`, like any control or BiDi character, stays in its word, which is then hidden (and
    // a heredoc's `EOF\r` line doesn't end a body the shell reads on). A `\` before a CRLF
    // escapes the `\r` and joins no lines, but its author meant a continuation: what the shell
    // reads after it isn't what was meant (`curl -u \` CRLF `pw` runs `pw`), so no word after
    // it is shown.
    let clean = text.trim();
    let (head, after) = match clean.find("\\\r\n") {
        Some(at) => (&clean[..at + 2], Some(&clean[at + 3..])),
        None => (clean, None),
    };
    let mut scrubbed = scrub_command_line(head);
    for line in after.into_iter().flat_map(|a| a.split('\n')) {
        scrubbed.push('\n');
        let words = line.split([' ', '\t']).filter(|w| !w.is_empty());
        scrubbed.push_str(&words.map(|_| HIDDEN).collect::<Vec<_>>().join(" "));
    }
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
                "cat scratch/NPM_AUTH=<hidden>",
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
            // A URL whose password holds `@`: hidden up to the authority's last one.
            (
                format!("git clone https://u:pa@{fake}@example.com/r.git"),
                "git clone https://<hidden>@example.com/r.git",
            ),
            // ANSI-C quoting: an escaped quote doesn't end the word.
            (
                format!("mysql -p $'{fake}\\' x' && ls src"),
                "mysql -p <hidden> && ls src",
            ),
            // Inside double quotes, an escaped quote doesn't end the word.
            (
                format!("mysql -p \"{fake}\\\" y\" app"),
                "mysql -p <hidden> app",
            ),
            // An escaped space doesn't end the word.
            (format!("mysql -p {fake}\\ y app"), "mysql -p <hidden> app"),
            // A heredoc ends only at a line that is exactly its delimiter.
            (
                format!("cat <<EOF\n  EOF\n{fake}\nEOF\nls src"),
                "cat <<EOF ⏎ <heredoc: 2 line(s) hidden> ⏎ EOF ⏎ ls src",
            ),
            // `<<-` drops leading tabs only.
            (
                format!("cat <<-EOF\n  EOF\n{fake}\n\t\tEOF\nls src"),
                "cat <<-EOF ⏎ <heredoc: 2 line(s) hidden> ⏎ EOF ⏎ ls src",
            ),
            // A value on the next line after a continuation.
            (
                format!("curl -u \\\n  user:{fake} https://x.example"),
                "curl -u <hidden> https://x.example",
            ),
            // A pipe at the end of a line feeds the next one.
            (
                format!("echo {fake} |\ndocker login --password-stdin -u bot"),
                "echo <hidden> | docker login --password-stdin -u <hidden>",
            ),
            (
                format!("cd x &&\necho {fake} |\ndocker login --password-stdin"),
                "cd x && echo <hidden> | docker login --password-stdin",
            ),
            // A value runs to the end of its shell word.
            (format!("FOO=a/{fake} make"), "FOO=<hidden> make"),
            (format!("FOO=a\\ {fake} make"), "FOO=<hidden> make"),
            (format!("FOO=\"a/b/{fake}\" make"), "FOO=<hidden> make"),
            // URLs with JSON-escaped slashes, without a scheme, or glued to other text.
            (
                format!("see https:\\/\\/u:{fake}@h.example"),
                "see https:\\/\\/<hidden>@h.example",
            ),
            (
                format!("see //u:{fake}@h.example/x"),
                "see //<hidden>@h.example/x",
            ),
            (
                format!("see _https://u:{fake}@h.example"),
                "see _https://<hidden>@h.example",
            ),
            // A word holding a control character is hidden whole, never split.
            (format!("tool --password\u{b}{fake}"), "tool <hidden>"),
            (format!("A=\u{200e}{fake} make"), "<hidden> <hidden>"),
            (format!("tool --token=\r{fake}"), "tool <hidden>"),
            // The word after one goes too: it may be the value of a hidden option name.
            (
                format!("tool --password\u{b} {fake}"),
                "tool <hidden> <hidden>",
            ),
            // A delimiter holding a control character is not shown when its line ends the body.
            (
                format!("cat <<EOF\u{1b}\n{fake}\nEOF\u{1b}\nls src"),
                "cat <hidden> ⏎ <heredoc: 1 line(s) hidden> ⏎ <hidden> ⏎ ls src",
            ),
            // A delimiter followed by a control or BiDi character: no plain line ends it.
            (
                format!("cat <<EOF\u{1b}\nEOF\n{fake}"),
                "cat <hidden> ⏎ <heredoc: 2 line(s) hidden>",
            ),
            (
                format!("cat <<EOF\u{200e}\nEOF\n{fake}"),
                "cat <hidden> ⏎ <heredoc: 2 line(s) hidden>",
            ),
            (
                format!("cat <<EOF\r\nEOF\n{fake}"),
                "cat <hidden> ⏎ <heredoc: 2 line(s) hidden>",
            ),
            (
                format!("cat <<EOF\u{b}\nEOF\n{fake}"),
                "cat <hidden> ⏎ <heredoc: 2 line(s) hidden>",
            ),
            (
                format!("cat <<EOF\u{c}\nEOF\n{fake}"),
                "cat <hidden> ⏎ <heredoc: 2 line(s) hidden>",
            ),
            // Two heredocs on one line: both bodies are hidden, in order.
            (
                format!("{{ cat <&3; cat <&4; }} 3<<A 4<<B\nx\nA\n{fake}\nB\nls"),
                "{ cat <&3; cat <&4; } 3<<A 4<<B ⏎ <heredoc: 1 line(s) hidden> ⏎ A ⏎ \
                 <heredoc: 1 line(s) hidden> ⏎ B ⏎ ls",
            ),
            // Blank lines after a `|` don't end the pipeline; after a lone `\` they do.
            (
                format!("echo {fake} |\n\n\ndocker login --password-stdin"),
                "echo <hidden> | docker login --password-stdin",
            ),
            (
                format!("echo {fake} |\\\n\ndocker login --password-stdin"),
                "echo <hidden> | docker login --password-stdin",
            ),
            ("ls \\\n\nrm x".into(), "ls ⏎ rm x"),
            // A body line ending in a continuation (unquoted delimiter) joins the next, which
            // then doesn't end the body; quoted, the body reads no `\`.
            (
                format!("cat <<EOF\nfoo\\\nEOF\n{fake}\nEOF\nls"),
                "cat <<EOF ⏎ <heredoc: 3 line(s) hidden> ⏎ EOF ⏎ ls",
            ),
            (
                format!("cat <<-EOF\n\tfoo\\\n\tEOF\n{fake}\n\tEOF\nls"),
                "cat <<-EOF ⏎ <heredoc: 3 line(s) hidden> ⏎ EOF ⏎ ls",
            ),
            (
                "cat <<'EOF'\nfoo\\\nEOF\nls src".into(),
                "cat <<'EOF' ⏎ <heredoc: 1 line(s) hidden> ⏎ EOF ⏎ ls src",
            ),
            // Quotes inside the delimiter: the shell drops them, so the line spelled with them
            // doesn't end the body (fail closed). A lone quote is not a quoted delimiter.
            (
                format!("cat <<E'O'F\nE'O'F\n{fake}\nEOF"),
                "cat <<E'O'F ⏎ <heredoc: 3 line(s) hidden>",
            ),
            (
                format!("cat <<E\"O\"F\nE\"O\"F\n{fake}\nEOF"),
                "cat <<E\"O\"F ⏎ <heredoc: 3 line(s) hidden>",
            ),
            (
                format!("cat <<'\n{fake}"),
                "cat <<' ⏎ <heredoc: 1 line(s) hidden>",
            ),
            // A tab inside quotes is part of the word, not a control character.
            ("tool \"a\tb\"".into(), "tool \"a\tb\""),
            // A pipe with no command before it.
            (
                "x ; | docker login --password-stdin".into(),
                "x ; | docker login --password-stdin",
            ),
            // A continuation after a multi-byte character.
            ("echo x€\\\ny".into(), "echo x€y"),
            // Blanks after the `|`, a CRLF, or a comment line before the next command.
            (
                format!("echo {fake} | \ndocker login --password-stdin"),
                "echo <hidden> | docker login --password-stdin",
            ),
            (
                format!("echo {fake} |\r\ndocker login --password-stdin"),
                "echo <hidden> | docker login --password-stdin",
            ),
            (
                format!("echo {fake} |\n# log in\ndocker login --password-stdin"),
                "echo <hidden> | docker login --password-stdin",
            ),
            // A quoted word is read as what it quotes.
            (
                format!("tool \"--password\" {fake} x"),
                "tool --password <hidden> x",
            ),
            (
                format!("curl -b \"session={fake}\""),
                "curl -b session=<hidden>",
            ),
            (format!("tool '--token' {fake}"), "tool --token <hidden>"),
            // A lone quote is not a quoted word.
            ("echo a \"".into(), "echo a \""),
            // An even run of backslashes is escaped backslashes, not a continuation.
            ("echo a\\\\\nls src".into(), "echo a\\\\ ⏎ ls src"),
            // A delimiter followed by a no-break space ends only at that exact line.
            (
                format!("cat <<EOF\u{a0}\nEOF\n{fake}\nEOF\u{a0}\nls src"),
                "cat <<EOF ⏎ <heredoc: 2 line(s) hidden> ⏎ EOF ⏎ ls src",
            ),
            // `<<$'EOF'` and `<<\EOF`: the rest is body.
            (
                format!("cat <<$'EOF'\n$EOF\n{fake}\nEOF"),
                "cat <<$'EOF' ⏎ <heredoc: 3 line(s) hidden>",
            ),
            (
                format!("cat <<\\EOF\n\\EOF\n{fake}"),
                "cat <<\\EOF ⏎ <heredoc: 2 line(s) hidden>",
            ),
            // A delimiter the shell's reading can't be told from: the rest is body.
            (
                format!("cat <<\\EOF\n{fake}\nEOF\nls src"),
                "cat <<\\EOF ⏎ <heredoc: 3 line(s) hidden>",
            ),
            (
                format!("cat <<$EOF\n$EOF\n{fake}"),
                "cat <<$EOF ⏎ <heredoc: 2 line(s) hidden>",
            ),
            // A `\` before a CRLF escapes the `\r` and joins no lines, but its author meant a
            // continuation: what the shell reads after it isn't what was meant (here it runs the
            // value as a program), so no word after it is shown.
            (
                format!("curl -u \\\r\n  user:{fake} https://x.example"),
                "curl -u <hidden> ⏎ <hidden> <hidden>",
            ),
            (
                format!("curl -u \\\r\n {fake} https://h.example/x"),
                "curl -u <hidden> ⏎ <hidden> <hidden>",
            ),
            (
                format!("cat <\\\r\n<EOF\n{fake}\nEOF\nls src"),
                "cat <hidden> ⏎ <hidden> ⏎ <hidden> ⏎ <hidden> ⏎ <hidden> <hidden>",
            ),
            // `\` and a line break inside a word: the shell reads one word.
            (
                format!("curl -u us\\\ner:{fake} https://x.example"),
                "curl -u <hidden> https://x.example",
            ),
            // A heredoc opened on a line that goes on: its body comes first, never joined.
            (
                format!("cat <<EOF |\n{fake}\nEOF\nwc -l"),
                "cat <<EOF | ⏎ <heredoc: 1 line(s) hidden> ⏎ EOF ⏎ wc -l",
            ),
            // The same with the `<<` split over a `\` join, mid-line and at the line's start.
            (
                format!("cat <\\\n<EOF |\n{fake}\nEOF\nwc -l"),
                "cat <<EOF | ⏎ <heredoc: 1 line(s) hidden> ⏎ EOF ⏎ wc -l",
            ),
            (
                format!("<\\\n<EOF |\n{fake}\nEOF"),
                "<<EOF | ⏎ <heredoc: 1 line(s) hidden> ⏎ EOF",
            ),
            // A `<<<` cut by the join is a here-string, not a heredoc: the join goes on.
            (
                format!("cat <<<\\\nw -u \\\n{fake}"),
                "cat <<<<hidden> -u <hidden>",
            ),
            // An `EOF\r` line doesn't end the body.
            (
                format!("cat <<EOF\nEOF\r\n{fake}\nEOF"),
                "cat <<EOF ⏎ <heredoc: 2 line(s) hidden> ⏎ EOF",
            ),
            // Lines that join into the delimiter end the body in bash and zsh but not in dash:
            // it runs to the end (in bash, here, a second heredoc holds the value).
            (
                format!("cat <<EOF\nEO\\\nF\ncat <<X\nEOF\n{fake}\nX\nls src"),
                "cat <<EOF ⏎ <heredoc: 7 line(s) hidden>",
            ),
            (
                format!("cat <<EOF\n\\\nEOF\necho after {fake}"),
                "cat <<EOF ⏎ <heredoc: 3 line(s) hidden>",
            ),
            // `<<-` drops tabs only where a joined line starts: `EO\` then a tab and `F` is no
            // delimiter.
            (
                format!("cat <<-EOF\n\tEO\\\n\tF\n{fake}\n\tEOF\nls src"),
                "cat <<-EOF ⏎ <heredoc: 3 line(s) hidden> ⏎ EOF ⏎ ls src",
            ),
            // A delimiter with only an opening quote has no end.
            (
                format!("cat <<'EOF\n{fake}\nEO\nls src"),
                "cat <<'EOF ⏎ <heredoc: 3 line(s) hidden>",
            ),
            (
                format!("cat <<\"EOF\n{fake}\nEO\nls src"),
                "cat <<\"EOF ⏎ <heredoc: 3 line(s) hidden>",
            ),
            // An operator glued to `<<` still opens a heredoc.
            (
                format!("echo hi &<<EOF\n{fake}\nEOF\necho after"),
                "echo hi &<<EOF ⏎ <heredoc: 1 line(s) hidden> ⏎ EOF ⏎ echo after",
            ),
            (
                format!("cat <-<<EOF\n{fake}\nEOF\necho after"),
                "cat <-<<EOF ⏎ <heredoc: 1 line(s) hidden> ⏎ EOF ⏎ echo after",
            ),
            // An opening quote alone is not a quoted word.
            ("tool '--user x".into(), "tool '--user x"),
        ];
        // Every row is checked, and a failure names each wrong row by its place and what was
        // wanted, never the input or the output: either may hold the dummy value.
        let mut wrong = Vec::new();
        for (i, (command, want)) in cases.iter().enumerate() {
            let got = shown(command, 500);
            if got.contains(&fake) {
                wrong.push(format!("case {i}: the dummy value is still there"));
            } else if got != *want {
                wrong.push(format!("case {i}: not shown as {want:?}"));
            }
            // A command a tool ran is kept default deny: no dummy value there either.
            if crate::record_command::shown_command(command, 500).contains(&fake) {
                wrong.push(format!(
                    "case {i}: the dummy value is in the command as recorded"
                ));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        // A home folder becomes `~`.
        if let Some(home) = home {
            let got = shown(&format!("cat {home}/notes/plan.md"), 500);
            assert!(!got.contains(&home), "the home folder is still there");
        }
    }

    #[test]
    fn a_long_chain_of_continued_lines_is_read_in_linear_time() {
        // 1 MiB of each form that joins lines: `|` at each line's end, blank lines after a `|`,
        // and lines of three backslashes (an escaped one, then a continuation). Rereading the
        // joined text on each join took over a minute for 64 KiB of the last two; one pass takes
        // a few seconds at most. Each runs on its own thread against the deadline, so the
        // quadratic form fails at the deadline rather than when it finally ends.
        let blank_lines = format!("a |{}", "\n".repeat(1024 * 1024));
        for (i, (text, start)) in [
            ("a |\n".repeat(256 * 1024), "a | a |"),
            (blank_lines, "a |"),
            ("\\\\\\\n".repeat(256 * 1024), "\\\\"),
        ]
        .into_iter()
        .enumerate()
        {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(shown(&text, 100).starts_with(start));
            });
            let joined = rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .unwrap_or_else(|_| panic!("form {i} took over 30 s"));
            assert!(joined, "form {i} was not joined");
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
