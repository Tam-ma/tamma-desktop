//! Where a chat message goes while a thread waits on its requirements questions.
//!
//! The rule is never to guess in a way that loses work: a message that reads as an answer is
//! the answer; a message that reads as a separate new request is never started on its own and
//! never dropped: the person is asked "Answer to the open questions, or a new request?".
//!
//! Tamma (the orchestrator) asks in the same chat. When Tamma asked the person something since
//! they last wrote, and asked it after the run's own open question (or the run asks nothing
//! right now), the message is the reply to Tamma and goes to Tamma. When both wait and the
//! run asked last, the person says which one it answers.

use super::policy;

/// What a chat message is, for a thread that waits on the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRoute {
    /// The answer to the open questions (at `ask`).
    Answer,
    /// The person approves the document (at `approve`).
    Approve,
    /// The person asks for a change to the document (at `approve`).
    Change,
    /// It reads as a separate request (or cannot be told apart): ask the person.
    Ask,
}

/// Who takes a chat message sent while the thread has an open requirements run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatTarget {
    /// The reply to what Tamma asked in chat: a normal Tamma turn takes it.
    Tamma,
    /// The requirements run (or the person, asked where it goes).
    Run(ChatRoute),
}

/// Whether Tamma asked the person something in chat since they last wrote, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TammaAsked {
    /// Tamma asked nothing since the person's last message.
    No,
    /// Tamma asked, and the run's open question came after it.
    BeforeRun,
    /// Tamma asked last (after the run's open question, or the run asks nothing now).
    Last,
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

/// Whole messages that approve the document.
const APPROVALS: &[&str] = &[
    "approve",
    "approved",
    "i approve",
    "approve it",
    "looks good",
    "looks good to me",
    "lgtm",
    "yes",
    "yes please",
    "ok",
    "okay",
    "go ahead",
    "ship it",
    "sounds good",
    "agreed",
    "موافق",
    "أوافق",
    "نعم",
    "تمام",
    "ممتاز",
    "اعتمد",
];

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

/// Phrases that ask the person for something, besides a question mark.
const ASKING: &[&str] = &[
    "confirm",
    "let me know",
    "tell me",
    "need from you",
    "need your",
    "say so",
    "please choose",
    "please pick",
    "please reply",
    "please answer",
    "أكد",
    "أكّد",
    "تأكيد",
    "أخبرني",
    "اختر",
];

/// Whether a Tamma chat message asks the person something: a question mark, or a request
/// such as "please confirm the test command". Words match whole ("confirmed" is no request).
pub fn asks_person(text: &str) -> bool {
    if text.contains(['?', '؟']) {
        return true;
    }
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric() && c != '\u{0651}')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    ASKING.iter().any(|phrase| {
        let want: Vec<&str> = phrase.split(' ').collect();
        words
            .windows(want.len())
            .any(|w| w.iter().zip(&want).all(|(a, b)| a == b))
    })
}

/// Where a person's chat message goes while the thread has an open requirements run.
/// `waiting_at` is the stage the run waits on the person at, if it waits.
pub fn route_chat(text: &str, waiting_at: Option<&str>, tamma: TammaAsked) -> ChatTarget {
    // "Work on issue #12" starts intake itself, never beside an open run: the person says.
    let work_request = crate::intake::parse_work_request(text).is_some();
    ChatTarget::Run(match (waiting_at, tamma) {
        (_, TammaAsked::Last) if !work_request && !text.trim().is_empty() => {
            return ChatTarget::Tamma
        }
        (Some(_), TammaAsked::BeforeRun) => ChatRoute::Ask,
        (Some(stage), _) => classify_chat(text, stage),
        (None, _) => ChatRoute::Ask,
    })
}

/// Classifies a chat message for a run waiting at `stage` (`ask` or `approve`).
pub fn classify_chat(text: &str, stage: &str) -> ChatRoute {
    if text.trim().is_empty() || reads_as_new_request(text) {
        return ChatRoute::Ask;
    }
    match stage {
        policy::APPROVE => {
            if APPROVALS.contains(&normalized(text).as_str()) {
                ChatRoute::Approve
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
        assert_eq!(
            classify_chat("Looks good!", policy::APPROVE),
            ChatRoute::Approve
        );
        assert_eq!(classify_chat("موافق", policy::APPROVE), ChatRoute::Approve);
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
    fn tamma_asks_with_a_question_or_a_request() {
        // The benchmark's wording: no question mark, still a request to the person.
        assert!(asks_person(
            "Please also confirm that it should run the project's test and lint checks (npm run test and npm run lint)."
        ));
        assert!(asks_person("Which branch should I use?"));
        assert!(asks_person("هل أستخدم npm run test؟"));
        assert!(asks_person("أكّد أوامر الفحص من فضلك."));
        assert!(asks_person("If you want something different, say so now."));
        assert!(!asks_person("Starting."));
        assert!(!asks_person(
            "I confirmed the bug: midnight counts as the next day."
        ));
    }

    #[test]
    fn a_reply_to_what_tamma_asked_last_goes_to_tamma() {
        let reply = "Confirmed: use npm run test and npm run lint.";
        // The run works on the person's answers (it asks nothing now): Tamma's question is open.
        assert_eq!(route_chat(reply, None, TammaAsked::Last), ChatTarget::Tamma);
        // The run waits too, but Tamma asked after it.
        assert_eq!(
            route_chat(reply, Some(policy::ASK), TammaAsked::Last),
            ChatTarget::Tamma
        );
        assert_eq!(
            route_chat(reply, Some(policy::APPROVE), TammaAsked::Last),
            ChatTarget::Tamma
        );
        // Both wait and the run asked last: the person says which one it answers.
        assert_eq!(
            route_chat(reply, Some(policy::ASK), TammaAsked::BeforeRun),
            ChatTarget::Run(ChatRoute::Ask)
        );
        // Tamma asked nothing: the run's rules as before.
        assert_eq!(
            route_chat(reply, Some(policy::ASK), TammaAsked::No),
            ChatTarget::Run(ChatRoute::Answer)
        );
        assert_eq!(
            route_chat(reply, None, TammaAsked::No),
            ChatTarget::Run(ChatRoute::Ask)
        );
        // "Work on issue #12" never starts a second flow on its own, nor does an empty message.
        assert_eq!(
            route_chat("work on issue #12", None, TammaAsked::Last),
            ChatTarget::Run(ChatRoute::Ask)
        );
        assert_eq!(
            route_chat("  ", None, TammaAsked::Last),
            ChatTarget::Run(ChatRoute::Ask)
        );
    }
}
