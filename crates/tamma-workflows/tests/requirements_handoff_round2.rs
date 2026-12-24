//! Follow the local question ID to its answer and verify the exact document the receipt names.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::json;
use tamma_workflows::requirements::{policy, stages::*};

#[test]
fn a_question_alias_and_object_options_reach_the_person_and_the_incorporation_turn() {
    let mut inputs = StageInputs {
        request: "Show the invoice total.".into(),
        round: 1,
        ..Default::default()
    };
    let response = json!({"questions":[{"question":"Which currency?", "options":[{"description":"USD"},"EUR",{},null]}]});
    let asked = read_reply(policy::ASK, &inputs, Ok(response.to_string()));
    let [q] = asked.local_questions.as_slice() else {
        panic!("expected one question")
    };
    assert_eq!(q.id, "r2q1");
    assert_eq!(q.text, "Which currency?");
    assert_eq!(q.options, ["USD", "EUR"]);
    assert_eq!(asked.receipt.questions, asked.local_questions);
    inputs.answers.push(AnswerRound {
        round: 2,
        answers: vec![Answer {
            question_id: q.id.clone(),
            answer: "EUR".into(),
        }],
        by: Some("person".into()),
        ..AnswerRound::default()
    });
    inputs.asked = asked.local_questions;
    let next = prompt(policy::INCORPORATE, None, &inputs);
    assert!(
        next.contains("Question r2q1: Which currency?\nAnswer: EUR"),
        "{next}"
    );
}

#[test]
fn a_resumed_draft_preserves_earlier_unanswered_points_and_hashes_the_final_text() {
    let inputs = StageInputs {
        request: "Show the invoice total.".into(),
        clarified: Some("Show the converted total.".into()),
        assumed: true,
        seeds: vec!["Which currency?".into()],
        earlier: Some(Earlier {
            request: "Show the invoice total.".into(),
            open_points: vec!["Which currency?".into(), "What rounding rule?".into()],
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut body = json!({"criteria":[{"id":"AC1","statement":"Display the converted amount."}],"openPoints":["Which currency?"]});
    let partial = read_reply(policy::WRITE, &inputs, Ok(body.to_string()));
    assert!(partial.document.is_none());
    assert!(partial.retry_note.unwrap().contains("2 total"));
    body["openPoints"] = json!([]);
    let final_turn = read_reply(policy::WRITE, &inputs, Ok(body.to_string()));
    let document = final_turn.document.unwrap();
    assert!(document.contains("Show the converted total."));
    assert_eq!(
        open_points(&document),
        ["Which currency?", "What rounding rule?"]
    );
    let reference = final_turn.receipt.document.unwrap();
    assert_eq!(reference.byte_len, document.len() as u64);
    assert_eq!(reference.sha256, sha256_hex(document.as_bytes()));
}
