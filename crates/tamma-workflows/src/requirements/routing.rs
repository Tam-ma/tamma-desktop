//! Where a chat message goes while a thread waits on its requirements questions.
//!
//! The rule is never to guess in a way that loses work: a message that reads as an answer is
//! the answer; a message that reads as a separate new request is never started on its own and
//! never dropped: the person is asked "Answer to the open questions, or a new request?".
//!
//! Tamma (the orchestrator) asks in the same chat, explicitly: it asks with its `chat.ask` tool,
//! and the question is stored as such (never read from its wording). While Tamma's question is
//! open and the run asks nothing right now, the message is the reply to Tamma and goes to Tamma.
//! While both wait, nothing is guessed: the person says which one the message answers.

use super::policy;

/// What a chat message is, for a thread that waits on the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRoute {
    /// The answer to the open questions (at `ask`).
    Answer,
    /// The person approves the document (at `approve`), with an explicit approval word.
    Approve,
    /// It reads as a yes but is no approval word ("yes", "looks good", "تمام"): nothing is
    /// approved, and the person is told how to approve (a wrong approval costs more than one
    /// more click).
    NotExact,
    /// The person asks for a change to the document (at `approve`).
    Change,
    /// It reads as a separate request (or cannot be told apart): ask the person.
    Ask,
}

/// Who takes a chat message sent while the thread has an open requirements run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatTarget {
    /// The reply to the question Tamma asked in chat: a normal Tamma turn takes it.
    Tamma,
    /// The requirements run (or the person, asked "answer or new request?").
    Run(ChatRoute),
    /// Tamma's question and the run's both wait: held, and the person says which one it answers.
    AskWhich,
}

/// Openers that mark a message as a separate new request.
const NEW_REQUEST_OPENERS: &[&str] = &[
    "new request",
    "new task",
    "another request",
    "another task",
    "another thing",
    "separate request",
    "separately",
    "unrelated",
    "different topic",
    "also can you",
    "can you also",
    "could you also",
    "one more thing",
    "طلب جديد",
    "مهمة جديدة",
    "طلب آخر",
    "موضوع آخر",
];

/// Words of a message that reads as a yes to the document without approving it ("Looks good",
/// "yes, approve", "Approve as described"): an approval is only the explicit word alone
/// ([`crate::orc::asks::is_exact_approval`]).
const AGREEING_WORDS: &[&str] = &[
    "approve",
    "approved",
    "i",
    "yes",
    "please",
    "ok",
    "okay",
    "go",
    "ahead",
    "looks",
    "good",
    "great",
    "to",
    "me",
    "lgtm",
    "ship",
    "it",
    "sounds",
    "agreed",
    "agree",
    "as",
    "described",
    "written",
    "is",
    "the",
    "requirements",
    "these",
    "this",
    "them",
    "plan",
    "fine",
    "sure",
    "نعم",
    "تمام",
    "ممتاز",
    "موافق",
    "أوافق",
    "اوافق",
    "اعتمد",
];

/// Whether every word of `text` is an agreeing word ([`AGREEING_WORDS`]).
fn only_agreeing_words(text: &str) -> bool {
    let lower = text.to_lowercase();
    let mut words = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .peekable();
    words.peek().is_some() && words.all(|w| AGREEING_WORDS.contains(&w))
}

fn normalized(text: &str) -> String {
    text.trim()
        .trim_end_matches(['.', '!', '،', '.'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Whether `text` reads as a separate new request rather than a reply.
fn reads_as_new_request(text: &str) -> bool {
    let t = normalized(text);
    if crate::intake::parse_work_request(text).is_some() {
        return true;
    }
    NEW_REQUEST_OPENERS
        .iter()
        .any(|o| t.starts_with(o) && t[o.len()..].starts_with([' ', ':', ',', '-']))
        || NEW_REQUEST_OPENERS.contains(&t.as_str())
}

/// Where a person's chat message goes while the thread has an open requirements run.
/// `waiting_at` is the stage the run waits on the person at, if it waits; `tamma_asked` says
/// whether a question Tamma asked with `chat.ask` is still open (no reply reached Tamma since).
pub fn route_chat(text: &str, waiting_at: Option<&str>, tamma_asked: bool) -> ChatTarget {
    match (waiting_at, tamma_asked) {
        // "Work on issue #12" starts intake itself, never beside an open run: the person says.
        _ if crate::intake::parse_work_request(text).is_some() => ChatTarget::Run(ChatRoute::Ask),
        (Some(_), true) => ChatTarget::AskWhich,
        (Some(stage), false) => ChatTarget::Run(classify_chat(text, stage)),
        (None, true) => ChatTarget::Tamma,
        (None, false) => ChatTarget::Run(ChatRoute::Ask),
    }
}

/// Classifies a chat message for a run waiting at `stage` (`ask` or `approve`).
pub fn classify_chat(text: &str, stage: &str) -> ChatRoute {
    if text.trim().is_empty() || reads_as_new_request(text) {
        return ChatRoute::Ask;
    }
    match stage {
        policy::APPROVE => {
            if crate::orc::asks::is_exact_approval(text) {
                ChatRoute::Approve
            } else if only_agreeing_words(text) {
                ChatRoute::NotExact
            } else {
                ChatRoute::Change
            }
        }
        _ => ChatRoute::Answer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_answers_and_separate_requests_are_asked_about() {
        assert_eq!(
            classify_chat("Only admins, and keep the old export.", policy::ASK),
            ChatRoute::Answer
        );
        assert_eq!(
            classify_chat("New request: add dark mode to settings", policy::ASK),
            ChatRoute::Ask
        );
        assert_eq!(
            classify_chat("Can you also rename the CLI?", policy::ASK),
            ChatRoute::Ask
        );
        assert_eq!(
            classify_chat("work on issue #12", policy::ASK),
            ChatRoute::Ask
        );
        assert_eq!(classify_chat("   ", policy::ASK), ChatRoute::Ask);
    }

    #[test]
    fn at_approval_a_reply_approves_or_asks_for_a_change() {
        // Only an explicit approval word approves.
        for word in [
            "approve",
            "Approved.",
            "I approve!",
            "موافق",
            "أوافق",
            "اعتمد",
        ] {
            assert_eq!(
                classify_chat(word, policy::APPROVE),
                ChatRoute::Approve,
                "{word}"
            );
        }
        // A generic yes approves nothing, and is no change either.
        for word in [
            "Looks good!",
            "yes",
            "ok",
            "lgtm",
            "ship it",
            "agreed",
            "approve it",
            "تمام",
            "نعم",
            "yes, approve",
            "Approve as described",
            "I approve these requirements.",
            "موافق تمام",
        ] {
            assert_eq!(
                classify_chat(word, policy::APPROVE),
                ChatRoute::NotExact,
                "{word}"
            );
        }
        // The explicit word alone approves, also in quotes or written with a plain alef.
        for word in ["approve", "\"approve\"", "«موافق»", "اوافق", "“Approved.”"] {
            assert_eq!(
                classify_chat(word, policy::APPROVE),
                ChatRoute::Approve,
                "{word}"
            );
        }
        assert_eq!(
            classify_chat("Drop the CSV criterion, keep JSON only.", policy::APPROVE),
            ChatRoute::Change
        );
        assert_eq!(
            classify_chat("New task: update the README", policy::APPROVE),
            ChatRoute::Ask
        );
    }

    #[test]
    fn a_reply_goes_to_tamma_only_while_its_question_is_the_one_open() {
        let reply = "Confirmed: use npm run test and npm run lint.";
        let run = |r| ChatTarget::Run(r);
        // The run works on the person's answers (it asks nothing now): Tamma's question is open.
        assert_eq!(route_chat(reply, None, true), ChatTarget::Tamma);
        // Both wait, at either step: never guessed, the person says which.
        assert_eq!(
            route_chat(reply, Some(policy::ASK), true),
            ChatTarget::AskWhich
        );
        assert_eq!(
            route_chat(reply, Some(policy::APPROVE), true),
            ChatTarget::AskWhich
        );
        // Tamma asked nothing: the run's rules as before.
        assert_eq!(
            route_chat(reply, Some(policy::ASK), false),
            run(ChatRoute::Answer)
        );
        assert_eq!(route_chat(reply, None, false), run(ChatRoute::Ask));
        // "Work on issue #12" is held as a request, never as a reply to Tamma.
        for (waiting, asked) in [(None, true), (Some(policy::ASK), true), (None, false)] {
            assert_eq!(
                route_chat("work on issue #12", waiting, asked),
                run(ChatRoute::Ask)
            );
        }
    }
}
