//! Where a chat message goes while a thread waits on its requirements questions.
//!
//! The rule is never to guess in a way that loses work: a message that reads as an answer is
//! the answer; a message that reads as a separate new request is never started on its own and
//! never dropped: the person is asked "Answer to the open questions, or a new request?".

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
}
