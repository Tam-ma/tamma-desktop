//! Which open points the person's answers settle (#1232), on the replies of a benchmark run
//! (roombook, 0.1.73). The person answered all five questions of the one round; the second
//! assessment then found four points: three low ones, and a medium one the writer linked to a
//! question about something else.

use super::*;

const ELAPSED: &str = "Decide: keep elapsed duration (UTC minutes) constant";
const MIDNIGHT: &str =
    "Allow an end at 00:00 the next day only where opening hours reach midnight (London 24h room)";
/// Linked by the writer to r1q4, which asks what happens when a new slot is taken.
const PAST: &str =
    "Ask: do individually moved later occurrences shift too, and are past ones excluded?";
/// A low recommendation that restates no question.
const FORM: &str = "Reuse the existing booking form pattern with labels and data-testid";

const NOT_ANSWERED: &str =
    "Some questions were not answered. Do not settle them: list each under openPoints.";
const NOT_SETTLED: &str = "Open points the person has not settled.";

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/roombook_answered_points.json")).unwrap()
}

/// The run's inputs after the person answered on the card, before the second assessment.
fn answered() -> StageInputs {
    let f = fixture();
    StageInputs {
        request: "Move a booking instead of cancelling and re-booking".into(),
        asked: serde_json::from_value(f["questions"].clone()).unwrap(),
        answers: vec![AnswerRound {
            round: 1,
            answers: serde_json::from_value(f["answers"].clone()).unwrap(),
            by: Some(crate::orc::asks::PERSON.into()),
            ..AnswerRound::default()
        }],
        round: 1,
        ..StageInputs::default()
    }
}

/// The write step's inputs: what the second assessment left, at the round cap.
fn at_write() -> StageInputs {
    let mut inp = answered();
    let out = read_reply(
        policy::ASSESS,
        &inp,
        Ok(fixture()["assessment"].to_string()),
    );
    inp.seeds = out.seeds.expect("the assessment's points");
    inp.minor = out.minor;
    inp.assumed = true;
    inp.assumption_reason = Some("round_cap".into());
    inp
}

fn write(inp: &StageInputs, reply: &Value) -> StageOutput {
    read_reply(policy::WRITE, inp, Ok(reply.to_string()))
}

#[test]
fn the_writer_is_never_told_an_answered_question_was_not_answered() {
    let prompt = prompt(policy::WRITE, None, &at_write());
    assert!(!prompt.contains(NOT_ANSWERED));
    // The first prompt already asks for the decisions, by question id.
    assert!(prompt.contains("The person answered these questions: r1q1, r1q2, r1q3, r1q4, r1q5."));
    // Only the point the answers may not cover is given as the person's.
    let (_, rest) = prompt.split_once(NOT_SETTLED).expect("the person's point");
    let theirs = rest.split("</tamma-open-points>").next().unwrap();
    assert!(theirs.contains(PAST));
    for low in [ELAPSED, MIDNIGHT, FORM] {
        assert!(!theirs.contains(low), "{low}");
        assert!(prompt.contains(low), "{low}");
    }
}

/// A question with no answer of the person's keeps today's wording, and its id says which.
#[test]
fn a_question_left_unanswered_is_still_listed_as_open() {
    for by in ["skipped", crate::orc::asks::BY] {
        let mut inp = at_write();
        let a = inp.answers[0].answers.remove(2);
        if by != "skipped" {
            inp.answers.push(AnswerRound {
                round: 1,
                answers: vec![a],
                by: Some(by.into()),
                ..AnswerRound::default()
            });
        }
        let prompt = prompt(policy::WRITE, None, &inp);
        assert!(prompt.contains(NOT_ANSWERED), "case={by}");
        assert!(
            prompt.contains("The person answered these questions: r1q1, r1q2, r1q4, r1q5."),
            "case={by}"
        );
        // Its point stays open whatever the writer decides.
        let out = write(&inp, &fixture()["second_write"]);
        let open = open_points(&out.document.expect("a document"));
        assert!(open.iter().any(|p| p == ELAPSED), "case={by}: {open:?}");
    }
}

/// The run's second reply decides all three linked points. The two low ones are Tamma's
/// decisions, shown with the answers they rest on. The medium one is the person's, whatever
/// question it is linked to: it is asked, and the document does not state the decision.
#[test]
fn a_point_the_answers_may_not_cover_goes_to_the_person_whatever_it_is_linked_to() {
    let out = write(&at_write(), &fixture()["second_write"]);
    assert_eq!(out.retry_code, None);
    let doc = out.document.expect("a document");
    assert_eq!(open_points(&doc), [PAST, FORM]);
    assert!(
        !doc.contains("those already past, are not changed"),
        "{doc}"
    );
    for low in [ELAPSED, MIDNIGHT] {
        assert!(doc.contains(&format!("- {low}: ")), "{doc}");
    }
    assert!(doc.contains("No preference; the ticket doesn't specify that."));
    let stated = out.assumptions.expect("the document's assumptions");
    assert!(
        !stated.iter().any(|a| a.line().contains(PAST)),
        "the approval card must not state it either"
    );
}

/// The run's first reply has no decision for the linked points: it goes back for the low ones
/// only, and never asks the writer to decide the person's point.
#[test]
fn the_send_back_never_asks_for_a_decision_on_the_persons_point() {
    let out = write(&at_write(), &fixture()["first_write"]);
    assert_eq!(out.retry_code, Some("linked_open_points"));
    let note = out.retry_note.unwrap();
    assert!(note.contains("r1q2, r1q3."), "{note}");
    assert!(!note.contains("r1q4"), "{note}");
}

/// When every point is low, restates an answered question and has its decision, nothing is
/// left for the open-points card, whether the writer still lists the points or not.
#[test]
fn no_point_is_open_when_every_one_was_answered() {
    let mut inp = at_write();
    inp.seeds.retain(|s| s == ELAPSED || s == MIDNIGHT);
    let mut reply = fixture()["second_write"].clone();
    let keep = |v: &Value, key: &str| -> Value {
        v.as_array()
            .unwrap()
            .iter()
            .filter(|e| e[key] == ELAPSED || e[key] == MIDNIGHT)
            .cloned()
            .collect()
    };
    reply["assumptions"] = keep(&reply["assumptions"], "about");
    let listed = keep(&reply["openPoints"], "point");
    for open in [listed, json!([])] {
        reply["openPoints"] = open;
        let out = write(&inp, &reply);
        assert_eq!(out.retry_code, None);
        let doc = out.document.expect("a document");
        assert!(open_points(&doc).is_empty(), "{doc}");
    }
}

/// The writer's own point, or a low one from an assessment made before the answers: nothing
/// but the writer says the answer covers it, so it stays open. A question's own text needs no
/// such word.
#[test]
fn a_point_only_the_writer_links_stays_open() {
    let mut inp = at_write();
    inp.minor.clear();
    let out = write(&inp, &fixture()["second_write"]);
    assert_eq!(out.retry_code, None);
    let open = open_points(&out.document.expect("a document"));
    assert_eq!(open, [ELAPSED, MIDNIGHT, PAST, FORM]);

    let question = inp.asked[2].text.clone();
    inp.seeds = vec![question.clone()];
    let mut reply = fixture()["second_write"].clone();
    reply["openPoints"] = json!([{"point": question, "restates": "r1q3"}]);
    reply["assumptions"] = json!([{"about": question, "chose": "Elapsed minutes",
        "keeps_existing": true, "why": "Left to Tamma", "ask_id": "r1q3"}]);
    let out = write(&inp, &reply);
    assert_eq!(out.retry_code, None);
    assert!(open_points(&out.document.expect("a document")).is_empty());
}

/// Low says the answers leave nothing to choose only when the assessment had read them.
#[test]
fn an_assessment_before_any_answer_marks_no_point_low() {
    let mut inp = answered();
    inp.answers.clear();
    let out = read_reply(
        policy::ASSESS,
        &inp,
        Ok(fixture()["assessment"].to_string()),
    );
    assert_eq!(out.seeds.map(|s| s.len()), Some(4));
    assert!(out.minor.is_empty());
}

/// What the assessment calls new, by the question it names for each point (#1232).
#[test]
fn only_a_point_no_asked_question_settles_opens_another_round() {
    let reply = |restates: [Value; 2]| {
        let [a, b] = restates;
        json!({"score": 0.6, "rationale": "Open.", "ambiguities": [
            {"description": PAST, "severity": "medium", "recommendation": PAST, "restates": a},
            {"description": FORM, "severity": "low", "recommendation": FORM, "restates": b},
        ]})
        .to_string()
    };
    for (restates, new) in [
        ([json!("r1q4"), Value::Null], false),
        ([Value::Null, json!("r1q4")], true),
        // No question with that id was asked: the point is new.
        ([json!("r9q9"), Value::Null], true),
    ] {
        let out = read_reply(policy::ASSESS, &answered(), Ok(reply(restates.clone())));
        assert_eq!(out.receipt.new_questions, Some(new), "{restates:?}");
        assert_eq!(out.seeds.unwrap(), [PAST, FORM], "no point is lost");
    }
}

/// A point that restates a question the person left blank is not asked in another round, but
/// nothing settles it: it stays open for their card, and Tamma's decision on it is not stated.
#[test]
fn a_point_that_restates_a_blank_question_stays_open() {
    let mut inp = at_write();
    inp.restated = vec![(PAST.into(), "r1q4".into())];
    let decided = write(&inp, &fixture()["second_write"]);
    let open = open_points(&decided.document.expect("a document"));
    assert_eq!(open, [FORM], "the answer settles it");
    for round in &mut inp.answers {
        round.answers.retain(|a| a.question_id != "r1q4");
    }
    let blank = write(&inp, &fixture()["second_write"]);
    let open = open_points(&blank.document.expect("a document"));
    assert_eq!(open, [PAST, FORM]);
    let asked = prompt(policy::ASK, None, &inp);
    assert!(!asked.contains(PAST), "{asked}");
}
