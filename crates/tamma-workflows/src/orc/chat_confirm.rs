//! A check command the person confirmed in their own chat words (#P0 "no asking twice").
//!
//! A start whose test or lint command the person has not confirmed waits on a card, even when
//! the autonomy dial lets the start itself run: the card is the person's OK for that command.
//! The v0.1.54 gridcalc benchmark showed the gap: Tamma asked "Can the work use `npm run test`
//! and `npm run lint`?", the person replied "Yes, confirmed: use npm run test and npm run
//! lint to verify", and the start still waited on **Approve and start**, with Tamma telling
//! them "a reply in the chat can't approve it".
//!
//! A command counts as confirmed in chat only from a message the verified local person typed
//! into the project chat (never Tamma's text, an agent's, an issue's or a file's), only for the
//! exact command line the start runs, and only when the message holds no doubt at all (a
//! negation, condition or refusal anywhere in it):
//!
//! - one of its sentences names the command exactly, with words that OK it ("yes", "use",
//!   "run", "confirmed"), and asks nothing; or
//! - Tamma's messages just before it asked permission to run or use that exact command, and
//!   the person's message is a plain yes and nothing else (with several questions asked, a yes
//!   to all of them, or a yes to the check question by its number).
//!
//! The person's messages are read newest first: a later message that doubts the checks
//! ("Actually, don't run npm run test") takes back an earlier OK. Anything else (a vague
//! answer, a command that differs by one argument, a mention that only describes it) leaves
//! the card in place.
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

/// What one of the person's messages says about running `line`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Said {
    /// It confirms the command.
    Confirms,
    /// It doubts the checks (a negation, condition or refusal next to them): no earlier
    /// message of theirs confirms it any more.
    Doubts,
    /// It says nothing either way: an earlier message decides.
    Nothing,
}

/// What the person's message `said` says about `line`, answering `before` (Tamma's messages
/// since their previous message).
pub(super) fn judge(said: &str, before: &str, line: &str) -> Said {
    let said = squeeze(said);
    let before = squeeze(before);
    if doubtful(&said) {
        // A bare "No." to Tamma's question about the command doubts it too.
        return if said.contains(line)
            || CHECK_WORDS.re().is_match(&said)
            || asked_permission(&before, line).is_some()
        {
            Said::Doubts
        } else {
            Said::Nothing
        };
    }
    if names_with_ok(&said, line) || yes_to_question(&said, &before, line) {
        Said::Confirms
    } else {
        Said::Nothing
    }
}

/// A sentence of `said` that names `line` exactly, OKs it in words of its own, and asks
/// nothing.
fn names_with_ok(said: &str, line: &str) -> bool {
    sentences(said).into_iter().any(|s| {
        !asks(s)
            && spans(s, line).is_some_and(|spans| {
                let rest = without(s, &spans);
                OK_WORDS.re().is_match(&rest)
            })
    })
}

/// Whether Tamma's messages `before` the person's reply asked their permission for every one
/// of `lines` (P0 v0.1.61). The Orchestrator, which read the reply against what it asked,
/// says the reply OKs the checks ("Yes, go ahead and do it now." is a yes however it is
/// worded); this proves there was such an ask for the reply to answer, so Tamma never confirms
/// a command nobody was asked about. The ask is one question that asks permission to use or run
/// (`PERMISSION` and `ACTION` words, with no negation or condition in it), naming each command
/// exactly either itself or in the sentence just before it ("I need your OK on the two
/// checks: npm run test and npm run lint. Can it use both?").
pub(super) fn asked_permission_for(before: &str, lines: &[String]) -> bool {
    let before = squeeze(before);
    let sentences = sentences(&before);
    !lines.is_empty()
        && sentences.iter().enumerate().any(|(i, question)| {
            asks(question)
                && !doubtful(question)
                && {
                    let named_in = |s: &str| {
                        let mut spans: Vec<(usize, usize)> = lines
                            .iter()
                            .filter_map(|line| spans(s, line))
                            .flatten()
                            .collect();
                        // `without` walks spans in order: commands named in either order.
                        spans.sort_unstable();
                        without(s, &spans)
                    };
                    let rest = named_in(question);
                    PERMISSION.re().is_match(&rest) && ACTION.re().is_match(&rest)
                }
                && lines.iter().all(|line| {
                    spans(question, line).is_some()
                        || i.checked_sub(1)
                            .and_then(|j| sentences.get(j))
                            .is_some_and(|prev| !doubtful(prev) && spans(prev, line).is_some())
                })
        })
}

/// Whether the person's reply `said` can be the yes the Orchestrator read it as: not empty,
/// not a question, an affirmative word in it, and no negation, condition, refusal, hedge or
/// deferral anywhere ("Maybe later", "Yes, but run lint manually", "Actually, check the code
/// first"). A reply that names some of `lines` must name all of them: "Yes, run npm run test",
/// when both checks were asked about, is not a yes to the lint command.
pub(super) fn reads_as_yes(said: &str, lines: &[String]) -> bool {
    let said = squeeze(said);
    if said.trim().is_empty() || asks(&said) || doubtful(&said) || HEDGE.re().is_match(&said) {
        return false;
    }
    let named = lines.iter().filter(|line| {
        sentences(&said)
            .into_iter()
            .any(|s| spans(s, line).is_some())
    });
    let named = named.count();
    (named == 0 || named == lines.len()) && AFFIRM.re().is_match(&said)
}

/// The person's whole message is a plain yes to Tamma's question asking permission to run or
/// use `line` (with several questions, a yes to all of them or to that one by number).
fn yes_to_question(said: &str, before: &str, line: &str) -> bool {
    let Some((asked, questions)) = asked_permission(before, line) else {
        return false;
    };
    if questions == 1 {
        return pure_yes(said);
    }
    if pure_yes(said) && ALL.re().is_match(said) {
        return true;
    }
    // "3) Yes": the number of the item the check question is in.
    let at = before.find(asked).unwrap_or(0);
    let Some(item) = ITEM
        .re()
        .captures_iter(&before[..at + asked.len()])
        .filter(|c| c.get(0).is_some_and(|m| m.start() <= at))
        .last()
        .map(|c| c[1].to_owned())
    else {
        return false;
    };
    ITEM.re().captures_iter(said).any(|c| {
        c[1] == item && {
            let from = c.get(0).map_or(0, |m| m.end());
            let to = ITEM
                .re()
                .find_at(said, from)
                .map_or(said.len(), |m| m.start());
            pure_yes(&said[from..to])
        }
    })
}

/// The question in `before` asking permission to run or use `line`, and how many questions
/// `before` asks in all.
fn asked_permission<'a>(before: &'a str, line: &str) -> Option<(&'a str, usize)> {
    let questions: Vec<&str> = sentences(before).into_iter().filter(|s| asks(s)).collect();
    let asked = questions.iter().find(|s| {
        !doubtful(s)
            && spans(s, line).is_some_and(|spans| {
                let rest = without(s, &spans);
                PERMISSION.re().is_match(&rest) && ACTION.re().is_match(&rest)
            })
    })?;
    Some((asked, questions.len()))
}

/// Text with every run of whitespace as one space.
fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Sentences, each with its end mark: a `.`, `!`, `?`, `\u{061F}` or `;` followed by a space
/// or the end (so `tests/a.py` stays whole).
fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if matches!(c, '.' | '!' | '?' | '\u{061F}' | ';')
            && chars.peek().is_none_or(|(_, n)| *n == ' ')
        {
            let end = i + c.len_utf8();
            out.push(&text[start..end]);
            start = end;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn asks(sentence: &str) -> bool {
    sentence.contains(['?', '\u{061F}'])
}

/// Quote marks a command may be written between.
fn quote(c: char) -> bool {
    matches!(
        c,
        '`' | '"' | '\'' | '\u{201C}' | '\u{201D}' | '\u{2018}' | '\u{2019}'
    )
}

/// Words that may follow an unquoted command in prose without being one of its arguments.
const PROSE_AFTER: &[&str] = &[
    "and", "or", "then", "to", "for", "as", "before", "after", "please", "too", "also", "both",
    "first", "so", "now", "again",
];

/// Where `sentence` names `line` as the whole command, each as a byte range (the quotes
/// included); `None` when it does not. A command between quotes must fill them exactly. An
/// unquoted one must stand alone: no flag, argument or path after it (`npm test -- --watch`
/// does not name `npm test`), and a one-word command counts only between quotes (`test` in
/// "Please test the login page" is a verb, not the command).
fn spans(sentence: &str, line: &str) -> Option<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = sentence[from..].find(line) {
        let start = from + at;
        let end = start + line.len();
        let prev = sentence[..start].chars().next_back();
        let next = sentence[end..].chars().next();
        let span = if let Some(open) = prev.filter(|c| quote(*c)) {
            let close = match open {
                '\u{201C}' => '\u{201D}',
                '\u{2018}' => '\u{2019}',
                c => c,
            };
            (next == Some(close)).then(|| (start - open.len_utf8(), end + close.len_utf8()))
        } else {
            (line.contains(' ')
                && prev.is_none_or(|c| c == ' ' || c == '(')
                && alone_after(&sentence[end..]))
            .then_some((start, end))
        };
        // Spans never overlap: a quote closing one command cannot open the next.
        let after_last = |(s, _): (usize, usize)| out.last().is_none_or(|&(_, e)| s >= e);
        if let Some(span) = span.filter(|&span| after_last(span)) {
            out.push(span);
            from = span.1;
            continue;
        }
        from = start + 1;
        while !sentence.is_char_boundary(from) {
            from += 1;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Whether what follows an unquoted command ends it: the end, punctuation that ends the
/// clause, or a prose word.
fn alone_after(rest: &str) -> bool {
    let mut chars = rest.chars();
    match chars.next() {
        None => true,
        Some('.' | ',' | ':' | ';' | '!' | '?' | '\u{061F}' | ')') => {
            chars.next().is_none_or(|c| c == ' ')
        }
        Some(' ') => {
            let word: String = rest[1..]
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect();
            let after = rest[1 + word.len()..].chars().next();
            PROSE_AFTER.contains(&word.to_ascii_lowercase().as_str())
                && after.is_none_or(|c| matches!(c, ' ' | '.' | ',' | ':' | ';' | '!'))
        }
        Some(_) => false,
    }
}

/// `sentence` without the `spans` it names the command in (so the command's own words, such
/// as `run` in `npm run test`, never count as the person's).
fn without(sentence: &str, spans: &[(usize, usize)]) -> String {
    let mut out = String::new();
    let mut at = 0;
    for &(start, end) in spans {
        if start > at {
            out.push_str(&sentence[at..start]);
        }
        out.push(' ');
        at = at.max(end);
    }
    out.push_str(&sentence[at..]);
    out
}

/// A plain yes and nothing more: "Yes", "Yes, confirmed", "Yes, go ahead", "Yes, confirmed
/// all 3".
fn pure_yes(text: &str) -> bool {
    PURE_YES.re().is_match(text.trim())
}

/// A negation, condition or refusal anywhere: the whole message is in doubt, since its scope
/// cannot be read safely ("Please don't run tests. Also npm run test touches staging").
fn doubtful(text: &str) -> bool {
    DOUBT.re().is_match(text)
}

struct Pattern(OnceLock<Regex>, &'static str);

impl Pattern {
    const fn new(pattern: &'static str) -> Self {
        Self(OnceLock::new(), pattern)
    }

    fn re(&self) -> &Regex {
        self.0
            .get_or_init(|| Regex::new(self.1).expect("chat confirmation pattern"))
    }
}

static DOUBT: Pattern = Pattern::new(
    r"(?i)\b(?:not|no|never|cannot|cant|nor|without|unable|instead|wait|stop|hold|if|unless|skip|avoid|omit|drop|disable|cancel|nope|nah|refuse|reject|except|broken)\b|n['\u{2019}]t\b",
);

static CHECK_WORDS: Pattern =
    Pattern::new(r"(?i)\b(?:tests?|testing|lint|linting|checks?|commands?)\b");

/// Words that OK a command. "run" only as the sentence's own verb ("Run npm run test"), since
/// a second command's text ("npm run test, then npm run lint") holds it too.
static OK_WORDS: Pattern = Pattern::new(
    r"(?i)\b(?:yes|yep|yeah|yup|sure|ok|okay|confirm|confirmed|approve|approved|agreed|use|go ahead|lgtm)\b|^\W*(?:please )?run\b",
);

/// Tamma asks permission or confirmation (not why something failed).
static PERMISSION: Pattern = Pattern::new(
    r"(?i)\b(?:(?:can|could|may|shall|should) (?:i|we|tamma|it|the work|the run|you)|is it (?:ok|okay|fine|alright)|ok(?:ay)? to|do you want|would you like|confirm|approve|allowed)\b",
);

static ACTION: Pattern =
    Pattern::new(r"(?i)\b(?:use|run|running|using|verify|execute|check with)\b");

static PURE_YES: Pattern = Pattern::new(
    r"(?i)^(?:yes|yep|yeah|yup|sure|ok|okay|confirmed|approved|agreed|correct|go ahead|sounds good|do it|please do|lgtm)(?:[\s,.!:-]+(?:yes|confirmed|approved|go ahead|please|do it|sounds good|lgtm|thanks|thank you|to (?:all|both)(?: of them)?|(?:confirmed )?all(?: \d+| of them| three| two)?|both))*[\s.!]*$",
);

/// Words that hedge, defer or qualify a reply: never a plain yes.
static HEDGE: Pattern = Pattern::new(
    r"(?i)\b(?:maybe|perhaps|later|only|just|but|however|actually|pause|unsure|not sure|probably|possibly|first|explain|why|what|how|hmm|hm|depends|rather|though|although|tomorrow|eventually)\b",
);

/// Words that say yes.
static AFFIRM: Pattern = Pattern::new(
    r"(?i)\b(?:yes|yep|yeah|yup|sure|ok|okay|confirm|confirmed|approve|approved|agreed|go ahead|go for it|do it|please do|sounds good|lgtm|proceed|fine|alright|all right)\b",
);

static ALL: Pattern = Pattern::new(r"(?i)\b(?:all|both)\b");

/// A numbered item: `3)`, `3.` or `3:` at the start or after a space.
static ITEM: Pattern = Pattern::new(r"(?:^|\s)(\d{1,2})[).:](?:\s|$)");

#[cfg(test)]
mod tests {
    use super::*;

    fn line(words: &[&str]) -> String {
        command_line(&words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>()).unwrap()
    }

    fn confirms(said: &str, before: &str, line: &str) -> bool {
        judge(said, before, line) == Said::Confirms
    }

    const BENCHMARK: &str = "Treat the first selected row as a header, and leave it in place, when its non-blank cells are all text and at least one cell below it in the selection holds a number; otherwise sort every selected row. Order like Excel: numbers, then text A\u{2192}Z ignoring case, then FALSE, TRUE; Z\u{2192}A reverses that, but empty cells always go last, and rows with equal keys keep their order in both directions. Formulas outside the sorted rows keep pointing at the same cells, as in Excel. Yes, confirmed: use npm run test and npm run lint to verify.";
    const ASKED: &str = "1) Header row. Should the first row stay in place? 2) Order. Numbers or text first? 3) Checks. Can the work use `npm run test` and `npm run lint` to verify the changes?";

    #[test]
    fn the_benchmark_reply_confirms_both_commands() {
        for words in [["npm", "run", "test"], ["npm", "run", "lint"]] {
            assert!(confirms(BENCHMARK, "", &line(&words)));
            assert!(confirms(BENCHMARK, ASKED, &line(&words)));
        }
    }

    #[test]
    fn a_plain_yes_confirms_only_what_tamma_asked_permission_for() {
        let asked = "Can the work use `npm run test` to verify the changes?";
        let test = line(&["npm", "run", "test"]);
        for yes in ["Yes.", "Yes, confirmed", "Yes, go ahead!", "ok"] {
            assert!(confirms(yes, asked, &test), "{yes}");
        }
        assert!(!confirms("Yes.", asked, &line(&["npm", "run", "lint"])));
        // Tamma stated it without asking: nothing the yes answers.
        assert!(!confirms("Yes.", "I will use `npm run test`.", &test));
        // A yes that says more is an answer to something else.
        assert!(!confirms("Yes, numbers first.", asked, &test));
        assert!(!confirms("go with your defaults", asked, &test));
        assert!(!confirms("Sounds odd.", asked, &test));
        // A yes that negates anything is no plain yes.
        assert!(!confirms("Yes, but not the tests.", asked, &test));
        // A question about the command is not a request to run it.
        assert!(!confirms(
            "Sure, here is the error.",
            "Why did npm run test fail?",
            &test
        ));
        assert!(!confirms(
            "Yes.",
            "Why did `npm run test` fail\u{061F}",
            &test
        ));
    }

    #[test]
    fn with_several_questions_a_yes_must_cover_the_check_question() {
        let test = line(&["npm", "run", "test"]);
        assert!(!confirms("Yes, numbers first.", ASKED, &test));
        assert!(!confirms("Yes.", ASKED, &test));
        assert!(confirms("Yes, confirmed all 3", ASKED, &test));
        assert!(confirms("Yes to all.", ASKED, &test));
        assert!(confirms(
            "1) Keep it. 2) Numbers first. 3) Yes",
            ASKED,
            &test
        ));
        assert!(!confirms(
            "1) Yes. 2) Numbers first. 3) Text first.",
            ASKED,
            &test
        ));
    }

    #[test]
    fn only_the_exact_command_affirmed_counts() {
        let test = line(&["npm", "run", "test"]);
        assert!(!confirms("Use npm run test:unit to verify.", "", &test));
        assert!(!confirms("Use pnpm run test to verify.", "", &test));
        assert!(!confirms("Should we use npm run test?", "", &test));
        assert!(!confirms("Use `npm run test --watch`.", "", &test));
        assert!(confirms("Use `npm run test`.", "", &test));
        assert!(confirms("Run npm run test, then npm run lint.", "", &test));
        assert!(confirms("Checks: use\nnpm   run\ttest", "", &test));
        // Naming it without OKing it describes it.
        assert!(!confirms("npm run test, then npm run lint", "", &test));
        assert!(!confirms("npm run test touches staging.", "", &test));
    }

    #[test]
    fn a_command_with_more_after_it_is_another_command() {
        let argv = |w: &[&str]| line(w);
        assert!(!confirms(
            "Run npm test -- --watch",
            "",
            &argv(&["npm", "test"])
        ));
        assert!(!confirms(
            "Use cargo test --lib",
            "",
            &argv(&["cargo", "test"])
        ));
        assert!(!confirms(
            "Use cargo test src/lib.rs",
            "",
            &argv(&["cargo", "test"])
        ));
        assert!(!confirms(
            "Please test the login page.",
            "",
            &argv(&["test"])
        ));
        assert!(!confirms("Yes, run test.", "", &argv(&["test"])));
        assert!(confirms("Yes, run `test`.", "", &argv(&["test"])));
        assert!(confirms(
            "Run pytest tests/a.py please.",
            "",
            &argv(&["pytest", "tests/a.py"])
        ));
    }

    #[test]
    fn commands_sharing_a_quote_or_overlapping_never_panic() {
        let test = line(&["test"]);
        assert!(confirms("use `test`test`", "", &test));
        let _ = judge("Yes.", "Can we run `test`test`?", &test);
        assert_eq!(
            spans("use `npm run test`npm run test`", "npm run test"),
            Some(vec![(4, 18)])
        );
        let to = line(&["to", "to"]);
        let _ = judge("use to to to", "", &to);
        assert_eq!(spans("use to to to", "to to"), Some(vec![(4, 9)]));
        assert_eq!(without("abcdef", &[(1, 4), (2, 3)]), "a  ef");
    }

    #[test]
    fn an_unquoted_command_may_end_a_question_and_a_bare_no_takes_it_back() {
        let test = line(&["npm", "run", "test"]);
        assert!(confirms("Yes.", "Can we run npm run test?", &test));
        assert_eq!(
            judge("No.", "Can we run npm run test?", &test),
            Said::Doubts
        );
    }

    #[test]
    fn conditions_refusals_and_negations_anywhere_doubt_it() {
        let test = line(&["npm", "run", "test"]);
        for said in [
            "Only if npm run test is fast",
            "npm run test is broken right now",
            "Skip npm run test",
            "Please don't run tests. Also npm run test touches staging.",
            "Use npm run test unless it is slow.",
            "Don't use npm run test.",
            "Do not run npm run test, it is slow.",
            "Use npm run lint instead of npm run test.",
            "Actually, don't run npm run test",
        ] {
            assert_eq!(judge(said, "", &test), Said::Doubts, "{said}");
        }
        // Doubt about something else says nothing about the checks.
        assert_eq!(
            judge("No, keep empty cells last.", "", &test),
            Said::Nothing
        );
    }

    /// v0.1.60 gridcalc-sort: Tamma named the commands in one sentence and asked in the next.
    /// The fast path still reads only a plain yes; the Orchestrator's reading of "Yes, go
    /// ahead and do it now." is checked against the question it answers.
    #[test]
    fn a_two_sentence_ask_is_a_question_about_both_commands() {
        let asked = "Before the GRID-112 work can start, I need your OK on the two checks it will run after each change: npm run test and npm run lint. Can it use both? You can also press Approve and start on the card at the end of the chat.";
        let (test, lint) = (line(&["npm", "run", "test"]), line(&["npm", "run", "lint"]));
        let both = [test.clone(), lint.clone()];
        assert!(asked_permission_for(asked, &both));
        assert!(asked_permission_for(asked, std::slice::from_ref(&test)));
        assert!(!asked_permission_for(
            asked,
            &[line(&["npm", "run", "build"])]
        ));
        // Named, but nothing asked; asked, but nothing named; an ask that is no permission.
        for before in [
            "I will use npm run test and npm run lint.",
            "Can I start now?",
            "Why did npm run test and npm run lint fail?",
            "npm run test and npm run lint are set up. Do you want numbers first?",
            "Should I not use npm run test and npm run lint?",
            "Can it use npm run test? I will skip npm run lint.",
        ] {
            assert!(!asked_permission_for(before, &both), "{before}");
        }
        assert!(asked_permission_for(
            "Can the work use `npm run test` and `npm run lint` to verify the changes?",
            &both
        ));
        // Named in the other order than the start runs them.
        assert!(asked_permission_for(
            "Can we use npm run lint and npm run test?",
            &both
        ));
        let mut spans = vec![(21, 33), (4, 16)];
        spans.sort_unstable();
        assert_eq!(
            without("use npm run lint and npm run test", &spans),
            "use   and  "
        );
        for yes in [
            "Yes, go ahead and do it now.",
            "Yes, do it now.",
            "Sure, go ahead and start now.",
            "Go ahead and do it.",
            "ok",
            "Yes, use npm run test and npm run lint.",
        ] {
            assert!(reads_as_yes(yes, &both), "{yes}");
        }
        for no in [
            "",
            "   ",
            "What does npm run lint do?",
            "Maybe later",
            "Yes, but run lint manually",
            "Actually, let's check the code first",
            "Yes, run npm run test",
            "\"Can it use both?\" you asked?",
            "Yes, but not the tests.",
            "Only if they are fast.",
            "Don't.",
            "Numbers first.",
            "Thanks",
        ] {
            assert!(!reads_as_yes(no, &both), "{no}");
        }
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
