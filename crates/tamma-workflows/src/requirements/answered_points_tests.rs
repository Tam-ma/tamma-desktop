//! Which open points the person's answers settle (#1232), on the replies of two benchmark runs
//! (roombook). In both the person answered all five questions of the one round, and the second
//! assessment then found four points. 0.1.73 rated three low, and its writer linked the medium
//! one to a question about something else. 0.1.70 rated a true repeat medium. A point is settled
//! only when it is an asked question in its own words and the person answered that question: a
//! link the writer adds (`restates` in the saved replies) says nothing.

use super::*;

const ELAPSED: &str = "Decide: keep elapsed duration (UTC minutes) constant";
const MIDNIGHT: &str =
    "Allow an end at 00:00 the next day only where opening hours reach midnight (London 24h room)";
/// Linked by the writer to r1q4, which asks what happens when a new slot is taken.
const PAST: &str =
    "Ask: do individually moved later occurrences shift too, and are past ones excluded?";
/// A low recommendation, about no question.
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
    inp.assumed = true;
    inp.assumption_reason = Some("round_cap".into());
    inp
}

fn write(inp: &StageInputs, reply: &Value) -> StageOutput {
    read_reply(policy::WRITE, inp, Ok(reply.to_string()))
}

/// Two points of the runs' replies written as the questions they repeat, r1q3 and r1q2, word for
/// word.
fn own_words(v: &Value) -> Value {
    let asked = answered().asked;
    let json = v
        .to_string()
        .replace(ELAPSED, &asked[2].text)
        .replace(MIDNIGHT, &asked[1].text);
    serde_json::from_str(&json).unwrap()
}

/// [`at_write`], with those two points in the questions' own words.
fn at_write_own_words() -> StageInputs {
    let mut inp = at_write();
    inp.seeds = serde_json::from_value(own_words(&json!(inp.seeds))).unwrap();
    inp
}

#[test]
fn the_writer_is_never_told_an_answered_question_was_not_answered() {
    let inp = at_write_own_words();
    let prompt = prompt(policy::WRITE, None, &inp);
    assert!(!prompt.contains(NOT_ANSWERED));
    // The first prompt already asks for the decisions, by question id.
    assert!(prompt.contains("The person answered these questions: r1q1, r1q2, r1q3, r1q4, r1q5."));
    // Every point is given the same way.
    let (_, rest) = prompt.split_once(LEFT_OPEN).expect("the open points");
    let points = rest.split("</tamma-open-points>").next().unwrap();
    for point in &inp.seeds {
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
        let mut inp = at_write_own_words();
        let own = inp.asked[2].text.clone();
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
        let out = write(&inp, &own_words(&fixture()["second_write"]));
        let open = open_points(&out.document.expect("a document"));
        assert!(open.contains(&own), "case={by}: {open:?}");
    }
}

/// The run's second reply decides three points. The two that are questions the person answered,
/// word for word, are Tamma's decisions, shown with the answers they rest on. The third is the
/// person's, whatever question the writer links it to: it is asked, and the document does not
/// state the decision. The recommendation is asked too.
#[test]
fn only_a_question_s_own_text_is_settled() {
    let inp = at_write_own_words();
    let out = write(&inp, &own_words(&fixture()["second_write"]));
    assert_eq!(out.retry_code, None);
    let doc = out.document.expect("a document");
    assert_eq!(open_points(&doc), [PAST, FORM]);
    assert!(
        !doc.contains("those already past, are not changed"),
        "{doc}"
    );
    for q in [&inp.asked[1], &inp.asked[2]] {
        assert!(doc.contains(&format!("- {}: ", q.text)), "{doc}");
    }
    assert!(doc.contains("No preference; the ticket doesn't specify that."));
    let stated = out.assumptions.expect("the document's assumptions");
    assert!(
        !stated.iter().any(|a| a.line().contains(PAST)),
        "the approval card must not state it either"
    );
}

/// The run as it was: every point is reworded, so every one is asked, the three it rated low
/// included. Neither the writer's links nor a rating settle a point.
#[test]
fn no_link_and_no_rating_settle_a_point() {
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

/// The run's first reply has no decision for the points: it goes back for the answered
/// questions only, and never asks the writer to decide the person's point.
#[test]
fn the_send_back_never_asks_for_a_decision_on_the_persons_point() {
    let out = write(&at_write_own_words(), &own_words(&fixture()["first_write"]));
    assert_eq!(out.retry_code, Some("linked_open_points"));
    let note = out.retry_note.unwrap();
    assert!(note.contains("r1q2, r1q3."), "{note}");
    assert!(!note.contains("r1q4"), "{note}");
}

/// When every point is an answered question and has its decision, nothing is left for the open-points card, whether the writer still lists the points or not.
#[test]
fn no_point_is_open_when_every_one_was_answered() {
    let mut inp = at_write_own_words();
    let own = [inp.asked[2].text.clone(), inp.asked[1].text.clone()];
    inp.seeds.retain(|s| own.contains(s));
    let mut reply = own_words(&fixture()["second_write"]);
    let keep = |v: &Value, key: &str| -> Value {
        v.as_array()
            .unwrap()
            .iter()
            .filter(|e| own.iter().any(|o| e[key] == o.as_str()))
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

/// Case and spacing do not make it another point.
#[test]
fn a_question_s_own_text_is_settled_whatever_its_case_and_spacing() {
    let mut inp = at_write();
    let question = inp.asked[2].text.clone();
    let shouted = format!("  {} ", question.to_uppercase());
    inp.seeds = vec![shouted.clone()];
    let mut reply = fixture()["second_write"].clone();
    reply["openPoints"] = json!([shouted]);
    reply["assumptions"] = json!([{"about": shouted, "chose": "Elapsed minutes",
        "keeps_existing": true, "why": "Left to Tamma", "ask_id": "r1q3"}]);
    let out = write(&inp, &reply);
    assert_eq!(out.retry_code, None);
    assert!(open_points(&out.document.expect("a document")).is_empty());
}

/// A decision on the open point itself is not stated, whether the writer names the point, links
/// it to an answered question or writes a plain line.
#[test]
fn a_decision_on_an_open_point_is_not_stated() {
    let chose = "Past meetings stay where they are";
    for decision in [
        json!({"about": PAST, "chose": chose, "keeps_existing": true,
            "why": "Follows the answer", "ask_id": "r1q4"}),
        json!({"about": PAST, "chose": chose, "keeps_existing": true, "why": "As today"}),
        json!(format!("{PAST}: {chose}")),
        json!(format!("{PAST} {chose}")),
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

/// While one point is open, Tamma's decision for a question answered "no preference" stays in
/// the document, however the writer names what it is about: a criterion is built on it (#1237
/// review, finding 3).
#[test]
fn a_decision_a_criterion_builds_on_stays_while_another_point_is_open() {
    let chose = "The elapsed length is kept";
    let mut inp = at_write();
    inp.seeds = vec![PAST.into(), "Reject amounts >= 100".into()];
    let own = inp.asked[2].text.clone();
    for decision in [
        json!({"about": own, "chose": chose, "keeps_existing": true, "why": "Left to Tamma",
            "ask_id": "r1q3"}),
        json!({"about": "How a move keeps its length", "chose": chose, "keeps_existing": true,
            "why": "Left to Tamma", "ask_id": "r1q3"}),
        json!(format!("Reject amounts >= 100 only for exports: {chose}")),
        json!(format!("Reject amounts >= 1000: {chose}")),
        json!(format!("Reject amounts <= 100: {chose}")),
    ] {
        let mut reply = fixture()["second_write"].clone();
        reply["criteria"][0]["statement"] = json!("A moved booking keeps its elapsed length");
        reply["criteria"][0]["source"] = json!("assumption");
        reply["assumptions"] = json!([decision]);
        reply["openPoints"] = json!(inp.seeds);
        let out = write(&inp, &reply);
        assert_eq!(out.retry_code, None, "{decision}");
        let doc = out.document.expect("a document");
        assert!(doc.contains("A moved booking keeps its elapsed length"));
        assert!(doc.contains(chose), "{decision}: {doc}");
        assert_eq!(open_points(&doc), inp.seeds, "{decision}");
        let stated = out.assumptions.expect("the document's assumptions");
        assert!(stated.iter().any(|a| a.line().contains(chose)));
    }
}

/// One rule for what an answer settles, in every prompt that shows the answers, and nothing that
/// says otherwise (#1237 review, finding 8).
#[test]
fn every_prompt_says_the_same_about_an_answered_question() {
    let inp = at_write_own_words();
    for stage in [policy::ASSESS, policy::ASK, policy::WRITE] {
        let text = prompt(stage, None, &inp);
        assert_eq!(text.matches(SETTLED_RULE).count(), 1, "{stage}: {text}");
        assert!(!text.contains("in any wording"), "{stage}: {text}");
    }
    let asked = prompt(policy::ASK, None, &inp);
    assert!(asked.contains(&format!("Open point: {PAST}")), "{asked}");
    assert!(asked.contains("ask each of them"), "{asked}");
    // The send-back asks for what the first prompt asked for.
    let mut reply = own_words(&fixture()["second_write"]);
    reply["assumptions"] = json!([]);
    reply["openPoints"] = json!(inp.seeds);
    let out = write(&inp, &reply);
    assert_eq!(out.retry_code, Some("linked_open_points"));
    let note = out.retry_note.unwrap();
    assert!(
        note.contains("Take each of them out of openPoints"),
        "{note}"
    );
}

/// Points left to Tamma that its document neither decides nor lists are not lost.
#[test]
fn a_point_left_to_tamma_with_no_decision_is_open() {
    let mut inp = at_write();
    inp.assumption_reason = Some(LEFT_TO_TAMMA.into());
    inp.seeds = vec!["Point A?".into(), "Point B?".into(), "Point C?".into()];
    let mut reply = fixture()["second_write"].clone();
    reply["openPoints"] = json!([]);
    reply["assumptions"] = json!([
        {"about": "Point A?", "chose": "Yes", "keeps_existing": true, "why": "As today"},
        "Point B: no",
    ]);
    let doc = write(&inp, &reply).document.expect("a document");
    assert_eq!(open_points(&doc), ["Point C?"], "{doc}");
    assert!(doc.contains("Point A?: Yes"), "{doc}");
}

/// Which rounds Tamma answered itself: ones with its answers and nothing of the person's.
#[test]
fn a_round_is_tammas_own_only_without_a_word_of_the_persons() {
    let round = |n: u32, by: Option<&str>, busy: bool| AnswerRound {
        round: n,
        note: Some("x".into()),
        by: by.map(str::to_owned),
        busy,
        ..AnswerRound::default()
    };
    let (tamma, person) = (Some(crate::orc::asks::BY), Some(crate::orc::asks::PERSON));
    for (rounds, own) in [
        (vec![], false),
        (vec![round(1, person, false)], false),
        (vec![round(1, None, false)], false),
        (vec![round(1, tamma, false)], true),
        (vec![round(1, person, false), round(1, tamma, false)], false),
        (vec![round(1, tamma, false), round(1, person, true)], true),
        (vec![round(1, person, false), round(2, tamma, false)], true),
    ] {
        assert_eq!(answered_a_round_itself(&rounds), own, "{rounds:?}");
    }
}

/// The 0.1.70 run, with its real ratings: three medium points, one of them a true repeat of a
/// question answered "no preference", and one low. All are reworded, so all four are the
/// person's. Had the repeat been r1q4 word for word, that one alone would be settled.
#[test]
fn a_repeat_rated_medium_is_settled_only_in_the_question_s_own_words() {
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

    let decided = |inp: &StageInputs| {
        let mut reply = f["write"].clone();
        reply["openPoints"] = json!(inp.seeds);
        reply["assumptions"] = json!([{"about": inp.seeds[0], "chose": "Elapsed minutes",
            "keeps_existing": true, "why": "Left to Tamma", "ask_id": "r1q4"}]);
        open_points(&write(inp, &reply).document.expect("a document"))
    };
    assert_eq!(decided(&inp), inp.seeds, "a reworded repeat is asked again");
    let question = inp.asked.iter().find(|q| q.id == "r1q4").unwrap();
    inp.seeds[0] = question.text.clone();
    assert_eq!(decided(&inp), inp.seeds[1..]);
}

/// What opens another round (#1232): a medium or high point that is no question already asked, a
/// reworded repeat included. The question itself, answered or not, does not.
#[test]
fn only_a_point_in_words_not_asked_yet_opens_another_round() {
    let question = answered().asked[3].text.clone();
    for (medium, low, new) in [
        (question.to_uppercase().as_str(), FORM, false),
        (PAST, question.as_str(), true),
        (PAST, FORM, true),
    ] {
        let reply = json!({"score": 0.6, "rationale": "Open.", "ambiguities": [
            {"description": medium, "severity": "medium", "recommendation": medium},
            {"description": low, "severity": "low", "recommendation": low},
        ]});
        let out = read_reply(policy::ASSESS, &answered(), Ok(reply.to_string()));
        assert_eq!(out.receipt.new_questions, Some(new), "{medium}");
        assert_eq!(out.seeds.unwrap(), [medium, low], "no point is lost");
    }
}

/// A point an earlier round was given to ask, open again in the same words, is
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

/// A step that says something needs the person while a point repeats: both are asked, once each
/// (#1237 review, finding 4).
#[test]
fn what_needs_the_person_is_asked_beside_a_repeated_point() {
    let mut inp = answered();
    inp.seeds = vec![PAST.into()];
    inp.asked_points = vec![PAST.into()];
    for (stop, asked) in [
        ("Who pays for it?", vec!["Who pays for it?", PAST]),
        (PAST, vec![PAST]),
    ] {
        let reply = json!({"needsPerson": stop});
        let out = read_reply(policy::ASK, &inp, Ok(reply.to_string()));
        let texts: Vec<&str> = out
            .local_questions
            .iter()
            .map(|q| q.text.as_str())
            .collect();
        assert_eq!(texts, asked);
        assert_eq!(out.receipt.questions.len(), asked.len());
    }
}

/// A point longer than what is sent is asked whole here, so its answer settles it (#1237 review,
/// finding 5). What leaves the computer stays within its limit.
#[test]
fn a_long_point_is_settled_by_its_answer() {
    for length in [499, 501, 700, 1000, 1400] {
        let point: String = format!("Decide {}", "how long bookings move ".repeat(80))
            .chars()
            .take(length)
            .collect();
        let assessment = json!({"score": 0.6, "rationale": "Open.", "ambiguities": [
            {"description": point, "severity": "medium", "recommendation": point}]});
        let mut inp = answered();
        let assess =
            |inp: &StageInputs| read_reply(policy::ASSESS, inp, Ok(assessment.to_string()));
        inp.seeds = assess(&inp).seeds.unwrap();
        inp.asked_points = inp.seeds.clone();
        let reply = json!({"phase": "questions", "questions": ["In short: how long?"]});
        let out = read_reply(policy::ASK, &inp, Ok(reply.to_string()));
        assert!(out.receipt.questions[0].text.chars().count() <= MAX_QUESTION_CHARS);
        inp.answers.push(AnswerRound {
            round: 2,
            answers: vec![Answer {
                question_id: out.local_questions[0].id.clone(),
                answer: "An hour".into(),
            }],
            by: Some(crate::orc::asks::PERSON.into()),
            ..AnswerRound::default()
        });
        inp.asked.extend(out.local_questions);
        inp.round = 2;
        assert_eq!(assess(&inp).receipt.new_questions, Some(false), "{length}");
        assert!(covers(&inp, &inp.seeds[0], "r2q1"), "{length}");
    }
}

/// A question the person left blank is not asked in another round in the same words, but nothing
/// settles it: it stays open for their card, and Tamma's decision on it is not stated.
#[test]
fn a_blank_question_stays_open() {
    let mut inp = at_write_own_words();
    let own = inp.asked[2].text.clone();
    for round in &mut inp.answers {
        round.answers.retain(|a| a.question_id != "r1q3");
    }
    let out = write(&inp, &own_words(&fixture()["second_write"]));
    let doc = out.document.expect("a document");
    assert_eq!(open_points(&doc), [own.as_str(), PAST, FORM]);
    assert!(!doc.contains(&format!("- {own}: ")), "{doc}");
    let asked = prompt(policy::ASK, None, &inp);
    assert!(asked.contains(PAST), "{asked}");
    assert!(!asked.contains(&format!("Open point: {own}")), "{asked}");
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

/// One doubtful point: it is asked in its own words, and nothing is claimed.
#[test]
fn a_doubtful_point_is_asked_in_its_own_words() {
    let mut inp = asked_and(&[Some("CSV"), Some("Admins")], crate::orc::asks::PERSON);
    inp.seeds.push(PAST.into());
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
