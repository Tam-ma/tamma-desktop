//! Which open points the person's answers settle (#1232), on the replies of two benchmark runs
//! (roombook). In both the person answered all five questions of the one round, and the second
//! assessment then found four points. 0.1.73 rated three low, and its writer linked the medium
//! one to a question about something else. 0.1.70 rated a true repeat medium. Neither reply has
//! `kind` or `restates` in its assessment: they are older than both.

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
const LEFT_OPEN: &str = "Points left open after the person's answers.";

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
    inp.restated = out.restated;
    inp.assumed = true;
    inp.assumption_reason = Some("round_cap".into());
    inp
}

fn write(inp: &StageInputs, reply: &Value) -> StageOutput {
    read_reply(policy::WRITE, inp, Ok(reply.to_string()))
}

/// [`at_write`], when the assessment also named the question each linked point restates, as
/// the writer did, except the one the writer linked to a question about something else.
fn at_write_agreed() -> StageInputs {
    let mut inp = at_write();
    inp.restated = vec![
        (ELAPSED.into(), "r1q3".into()),
        (MIDNIGHT.into(), "r1q2".into()),
    ];
    inp
}

#[test]
fn the_writer_is_never_told_an_answered_question_was_not_answered() {
    let prompt = prompt(policy::WRITE, None, &at_write_agreed());
    assert!(!prompt.contains(NOT_ANSWERED));
    // The first prompt already asks for the decisions, by question id.
    assert!(prompt.contains("The person answered these questions: r1q1, r1q2, r1q3, r1q4, r1q5."));
    // Every point is given the same way: which question the assessment named is not told, so
    // the writer's own link is independent of it.
    let (_, rest) = prompt.split_once(LEFT_OPEN).expect("the open points");
    let points = rest.split("</tamma-open-points>").next().unwrap();
    for point in [ELAPSED, MIDNIGHT, PAST, FORM] {
        assert!(
            points.contains(&format!("Open point: {point}\n")),
            "{point}"
        );
    }
    assert_eq!(
        prompt.matches("\"about\" as").count(),
        1,
        "one rule for \"about\": {prompt}"
    );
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

/// The run's second reply decides all three linked points. The two the assessment also named
/// the same question for are Tamma's decisions, shown with the answers they rest on. The third
/// is the person's, whatever question the writer links it to: it is asked, and the document
/// does not state the decision. The recommendation is asked too.
#[test]
fn a_point_only_the_writer_links_goes_to_the_person() {
    let out = write(&at_write_agreed(), &fixture()["second_write"]);
    assert_eq!(out.retry_code, None);
    let doc = out.document.expect("a document");
    assert_eq!(open_points(&doc), [PAST, FORM]);
    assert!(
        !doc.contains("those already past, are not changed"),
        "{doc}"
    );
    for settled in [ELAPSED, MIDNIGHT] {
        assert!(doc.contains(&format!("- {settled}: ")), "{doc}");
    }
    assert!(doc.contains("No preference; the ticket doesn't specify that."));
    let stated = out.assumptions.expect("the document's assumptions");
    assert!(
        !stated.iter().any(|a| a.line().contains(PAST)),
        "the approval card must not state it either"
    );
}

/// The run as it was: its assessment named no question, so every point is asked, the three it
/// rated low included. No rating settles a point.
#[test]
fn no_rating_settles_a_point() {
    let out = write(&at_write(), &fixture()["second_write"]);
    assert_eq!(out.retry_code, None);
    let doc = out.document.expect("a document");
    assert_eq!(open_points(&doc), [ELAPSED, MIDNIGHT, PAST, FORM]);
    for point in [ELAPSED, MIDNIGHT, PAST] {
        assert!(!doc.contains(&format!("- {point}: ")), "{doc}");
    }
    // Nor does the overall verdict: with only low points left the run is not "assumed".
    let mut clear = at_write();
    clear.assumed = false;
    clear.assumption_reason = None;
    let out = write(&clear, &fixture()["second_write"]);
    assert_eq!(
        open_points(&out.document.expect("a document")),
        [ELAPSED, MIDNIGHT, PAST, FORM]
    );
}

/// The two steps must name the same question.
#[test]
fn two_steps_that_name_different_questions_settle_nothing() {
    let mut inp = at_write_agreed();
    inp.restated[0].1 = "r1q5".into();
    let out = write(&inp, &fixture()["second_write"]);
    assert_eq!(
        open_points(&out.document.expect("a document")),
        [ELAPSED, PAST, FORM]
    );
}

/// The run's first reply has no decision for the linked points: it goes back for the settled
/// ones only, and never asks the writer to decide the person's point.
#[test]
fn the_send_back_never_asks_for_a_decision_on_the_persons_point() {
    let out = write(&at_write_agreed(), &fixture()["first_write"]);
    assert_eq!(out.retry_code, Some("linked_open_points"));
    let note = out.retry_note.unwrap();
    assert!(note.contains("r1q2, r1q3."), "{note}");
    assert!(!note.contains("r1q4"), "{note}");
}

/// When every point restates an answered question for both steps and has its decision, nothing
/// is left for the open-points card, whether the writer still lists the points or not.
#[test]
fn no_point_is_open_when_every_one_was_answered() {
    let mut inp = at_write_agreed();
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

/// A question's own text, whatever its case and spacing, needs no link from the assessment.
#[test]
fn a_question_s_own_text_is_settled_by_its_answer() {
    let mut inp = at_write();
    let question = inp.asked[2].text.clone();
    let shouted = format!("  {} ", question.to_uppercase());
    inp.seeds = vec![shouted.clone()];
    let mut reply = fixture()["second_write"].clone();
    reply["openPoints"] = json!([{"point": shouted, "restates": "r1q3"}]);
    reply["assumptions"] = json!([{"about": shouted, "chose": "Elapsed minutes",
        "keeps_existing": true, "why": "Left to Tamma", "ask_id": "r1q3"}]);
    let out = write(&inp, &reply);
    assert_eq!(out.retry_code, None);
    assert!(open_points(&out.document.expect("a document")).is_empty());
}

/// While its point is asked, no decision on it stays in the document: neither one whose
/// `about` rewords the point, nor a plain line that starts with it.
#[test]
fn a_reworded_or_plain_decision_on_an_open_point_is_not_stated() {
    let chose = "Past meetings stay where they are";
    for decision in [
        json!({"about": "Whether past meetings move", "chose": chose, "keeps_existing": true,
            "why": "Follows the answer", "ask_id": "r1q4"}),
        json!(format!("{PAST}: {chose}")),
    ] {
        for listed in [true, false] {
            let mut inp = at_write();
            inp.seeds = vec![PAST.into()];
            let mut reply = fixture()["second_write"].clone();
            reply["assumptions"] = json!([decision]);
            reply["openPoints"] = if listed { json!([PAST]) } else { json!([]) };
            let out = write(&inp, &reply);
            assert_eq!(out.retry_code, None, "{decision}");
            let doc = out.document.expect("a document");
            assert_eq!(open_points(&doc), [PAST], "{decision}");
            assert!(!doc.contains(chose), "{doc}");
            let stated = out.assumptions.expect("the document's assumptions");
            assert!(!stated.iter().any(|a| a.line().contains(chose)));
        }
    }
}

/// The 0.1.70 run, with its real ratings: three medium points, one of them a true repeat of a
/// question answered "no preference", and one low. It named no questions, so all four are the
/// person's. Had both steps named r1q4 for the repeat, that one alone would be settled.
#[test]
fn a_repeat_rated_medium_is_settled_only_when_both_steps_name_its_question() {
    let f: Value =
        serde_json::from_str(include_str!("fixtures/roombook_0170_medium_points.json")).unwrap();
    let mut inp = answered();
    inp.asked = serde_json::from_value(f["questions"].clone()).unwrap();
    inp.answers[0].answers = serde_json::from_value(f["answers"].clone()).unwrap();
    let severities: Vec<&str> = f["assessment"]["ambiguities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["severity"].as_str().unwrap())
        .collect();
    assert_eq!(severities, ["medium", "medium", "low", "medium"]);
    let out = read_reply(policy::ASSESS, &inp, Ok(f["assessment"].to_string()));
    assert_eq!(out.receipt.new_questions, Some(true));
    inp.seeds = out.seeds.unwrap();
    inp.assumed = true;
    inp.assumption_reason = Some("no_new_questions".into());
    // The run's own document: all four points, reworded, as plain text.
    let own = write(&inp, &f["write"]);
    assert_eq!(open_points(&own.document.expect("a document")).len(), 4);

    let length = inp.seeds[0].clone();
    let mut reply = f["write"].clone();
    reply["openPoints"] = json!(inp.seeds);
    reply["openPoints"][0] = json!({"point": length, "restates": "r1q4", "description": length});
    reply["assumptions"] = json!([{"about": length, "chose": "Elapsed minutes",
        "keeps_existing": true, "why": "Left to Tamma", "ask_id": "r1q4"}]);
    let open = |inp: &StageInputs| open_points(&write(inp, &reply).document.expect("a document"));
    assert_eq!(open(&inp), inp.seeds, "the writer alone settles nothing");
    let mut agreed = inp.clone();
    agreed.restated = vec![(length, "r1q4".into())];
    assert_eq!(open(&agreed), inp.seeds[1..]);
}

/// What the assessment calls new, by the question it names for each point (#1232).
#[test]
fn only_a_point_no_asked_question_settles_opens_another_round() {
    let reply = |restates: [Value; 2]| {
        let [a, b] = restates;
        json!({"score": 0.6, "rationale": "Open.", "ambiguities": [
            {"description": PAST, "severity": "medium", "recommendation": PAST,
                "kind": "question", "restates": a},
            {"description": FORM, "severity": "low", "recommendation": FORM,
                "kind": "question", "restates": b},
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

/// Advice on how to build it is never settled by a link, nor is a point that does not say what
/// it is. A question's own text is, without one.
#[test]
fn a_recommendation_is_never_settled_by_a_link() {
    let question = answered().asked[0].text.clone();
    for (text, kind, expected) in [
        (FORM, json!("recommendation"), None),
        (FORM, Value::Null, None),
        (FORM, json!("question"), Some("r1q1")),
        (question.as_str(), json!("recommendation"), Some("r1q1")),
    ] {
        let reply = json!({"score": 0.6, "rationale": "Open.", "ambiguities": [
            {"description": text, "severity": "low", "recommendation": text,
                "kind": kind, "restates": "r1q1"}]});
        let mut inp = answered();
        let out = read_reply(policy::ASSESS, &inp, Ok(reply.to_string()));
        let named = out.restated.first().map(|(_, id)| id.as_str());
        assert_eq!(named, expected, "{text} {kind}");
        // The writer names the question too: still asked unless the assessment did.
        inp.seeds = out.seeds.unwrap();
        inp.restated = out.restated;
        let mut written = fixture()["second_write"].clone();
        written["openPoints"] = json!([{"point": text, "restates": "r1q1"}]);
        written["assumptions"] = json!([{"about": text, "chose": "As the booking form does",
            "keeps_existing": true, "why": "Advice", "ask_id": "r1q1"}]);
        let doc = write(&inp, &written).document.expect("a document");
        assert_eq!(open_points(&doc).is_empty(), expected.is_some(), "{doc}");
    }
}

/// A point an earlier round was given to ask, open again in the same words and with no link, is
/// asked in its own words, however the model words its question.
#[test]
fn a_repeated_point_is_asked_in_its_own_words() {
    let mut inp = answered();
    inp.seeds = vec![PAST.into()];
    let reply = json!({"phase": "questions", "questions": ["Do past meetings move as well?"]});
    let texts = |inp: &StageInputs| -> Vec<String> {
        let out = read_reply(policy::ASK, inp, Ok(reply.to_string()));
        assert_eq!(out.asked_points, [PAST]);
        out.local_questions.into_iter().map(|q| q.text).collect()
    };
    assert_eq!(texts(&inp), ["Do past meetings move as well?"]);
    inp.asked_points = vec![PAST.into()];
    assert_eq!(texts(&inp), [PAST]);
}

/// A point that restates a question the person left blank is not asked in another round, but
/// nothing settles it: it stays open for their card, and Tamma's decision on it is not stated.
#[test]
fn a_point_that_restates_a_blank_question_stays_open() {
    let mut inp = at_write();
    inp.restated = vec![(PAST.into(), "r1q4".into())];
    let decided = write(&inp, &fixture()["second_write"]);
    let open = open_points(&decided.document.expect("a document"));
    assert_eq!(open, [ELAPSED, MIDNIGHT, FORM], "the answer settles it");
    for round in &mut inp.answers {
        round.answers.retain(|a| a.question_id != "r1q4");
    }
    let blank = write(&inp, &fixture()["second_write"]);
    let open = open_points(&blank.document.expect("a document"));
    assert_eq!(open, [ELAPSED, MIDNIGHT, PAST, FORM]);
    let asked = prompt(policy::ASK, None, &inp);
    assert!(!asked.contains(PAST), "{asked}");
}

/// The point's own text is the question the person answered with `answer` (`None`: left blank).
fn asked_and(answers: &[Option<&str>], by: &str) -> StageInputs {
    let asked: Vec<ReqQuestion> = (1..=answers.len())
        .map(|n| ReqQuestion {
            id: format!("r1q{n}"),
            text: format!("Point {n}?"),
            options: vec![],
        })
        .collect();
    let given = |by: &str, keep: &dyn Fn(usize) -> bool| AnswerRound {
        round: 1,
        answers: answers
            .iter()
            .enumerate()
            .filter(|(i, _)| keep(*i))
            .filter_map(|(i, a)| {
                Some(Answer {
                    question_id: format!("r1q{}", i + 1),
                    answer: (*a)?.to_owned(),
                })
            })
            .collect(),
        by: Some(by.to_owned()),
        ..AnswerRound::default()
    };
    // The first answer is always the person's; the others are `by`'s.
    let mut rounds = vec![given(crate::orc::asks::PERSON, &|i| i == 0)];
    rounds.push(given(by, &|i| i > 0));
    StageInputs {
        seeds: asked.iter().map(|q| q.text.clone()).collect(),
        asked,
        answers: rounds,
        round: 1,
        settles_ask: true,
        ..StageInputs::default()
    }
}

fn ask(inp: &StageInputs, questions: Value) -> (Vec<String>, Option<String>) {
    let reply = json!({"phase": "questions", "questions": questions});
    let out = read_reply(policy::ASK, inp, Ok(reply.to_string()));
    (
        out.local_questions.into_iter().map(|q| q.text).collect(),
        out.receipt.settled_by,
    )
}

/// What an `ask` step with nothing to ask says settled the points: only the person's own word.
#[test]
fn an_ask_step_says_what_settled_the_points_only_from_the_persons_answers() {
    const PERSON: &str = crate::orc::asks::PERSON;
    let left = "No preference. Use your judgment.";
    for (case, answers, by, asked, settled) in [
        (
            "answers",
            vec![Some("CSV"), Some("Admins")],
            PERSON,
            vec![],
            Some("answers"),
        ),
        (
            "left",
            vec![Some(left), Some(left)],
            PERSON,
            vec![],
            Some("left_to_tamma"),
        ),
        (
            "mixed",
            vec![Some("CSV"), Some(left)],
            PERSON,
            vec![],
            Some("left_to_tamma"),
        ),
        (
            "skipped",
            vec![Some("CSV"), None],
            PERSON,
            vec![],
            Some("left_to_tamma"),
        ),
        (
            "orchestrator",
            vec![Some("CSV"), Some("Admins")],
            crate::orc::asks::BY,
            vec!["Point 2?"],
            None,
        ),
    ] {
        let inp = asked_and(&answers, by);
        let (questions, by) = ask(&inp, json!([]));
        assert_eq!(questions, asked, "{case}");
        assert_eq!(by.as_deref(), settled, "{case}");
        // A question already answered, repeated by the model, changes nothing.
        let (questions, by) = ask(&inp, json!(["point 1"]));
        assert_eq!(questions, asked, "{case}");
        assert_eq!(by.as_deref(), settled, "{case}");
        // A server that does not take it is told nothing.
        let mut old = inp.clone();
        old.settles_ask = false;
        assert_eq!(ask(&old, json!([])), (vec![], None), "{case}");
    }
}

/// One doubtful point: it is asked in its own words, and nothing is claimed. The assessment's
/// link alone does not settle it, for no second step has named the question yet.
#[test]
fn a_doubtful_point_is_asked_in_its_own_words() {
    let mut inp = asked_and(&[Some("CSV"), Some("Admins")], crate::orc::asks::PERSON);
    inp.seeds.push(PAST.into());
    inp.restated = vec![(PAST.into(), "r1q2".into())];
    assert_eq!(ask(&inp, json!([])), (vec![PAST.to_owned()], None));
    // The model's own new question goes as it is.
    assert_eq!(
        ask(&inp, json!(["Which locale?", "Point 2?"])),
        (vec!["Which locale?".to_owned()], None)
    );
    // No point is known (a restart before the assessment's were kept): nothing is claimed.
    inp.seeds.clear();
    assert_eq!(ask(&inp, json!([])), (vec![], None));
}
