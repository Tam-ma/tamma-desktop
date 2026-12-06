#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use serde_json::json;
use tamma_decide::Answer;
use tamma_jev_eval::{
    context::ContextMode,
    jev::{check_reply, FakeJev, Jev, JevRequest},
    points::{Kind, POINTS},
};

#[test]
fn offline_fake_answers_every_code_built_question_in_display_order() {
    let fake = FakeJev::first_option();
    let mut calls = 0;
    for point in POINTS {
        let Some(asked) = point.asked() else {
            assert!(point.from_case);
            continue;
        };
        let order: Vec<_> = asked.options.iter().rev().map(|o| o.id.clone()).collect();
        let request = JevRequest {
            case_id: "fixture",
            point,
            asked,
            mode: ContextMode::Full,
            state: json!({}),
            order,
        };
        let reply = fake.ask_unchecked(&request).unwrap();
        assert_eq!(check_reply(&request, &reply), Ok(()), "{}", point.id);
        let raw = reply.raw_answers(&request.asked);
        match (&request.asked.kind, &raw[&request.asked.question]) {
            (Kind::Choice, Answer::Choice { choice, .. }) => assert_eq!(choice, &request.order[0]),
            (Kind::Score, Answer::Score { score, .. }) => assert_eq!(*score, 0.0),
            (Kind::Noul, Answer::Noul { noul }) => assert_eq!(*noul, 0.6),
            _ => panic!("unexpected answer shape for {}", point.id),
        }
        assert_eq!(reply.none_fits.is_some(), request.asked.asks_choice());
        calls += 1;
    }
    assert_eq!(fake.calls(), calls);
}

#[test]
fn all_tighten_only_baselines_resist_looser_or_unknown_answers() {
    for p in POINTS {
        let Some(actions) = p.tighten_only else {
            continue;
        };
        for (i, &baseline) in actions.iter().enumerate() {
            assert_eq!(p.strictness(baseline), Some(i));
            assert_eq!(p.applied(baseline, None), baseline);
            assert_eq!(p.applied(baseline, Some("unrecognized")), baseline);
            for (j, &answer) in actions.iter().enumerate() {
                assert_eq!(p.applied(baseline, Some(answer)), actions[i.max(j)]);
            }
        }
    }
}

#[test]
fn summary_rows_round_trip_modes_and_report_calls_in_catalog_order() {
    use tamma_jev_eval::{case, context::Builders, metrics, points, runner};
    let cases = case::builtin().unwrap();
    let run = runner::run(
        &cases,
        &FakeJev::first_option(),
        &Builders::default(),
        &runner::RunConfig {
            shuffles: 1,
            ..Default::default()
        },
    );
    let report = metrics::report(&cases, &run, 1);
    let summary = metrics::summary(&report);
    let order = points::order();
    let mut previous = 0;
    let mut rows = 0;
    for line in summary
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with("calls "))
    {
        let fields: Vec<_> = line.split_whitespace().collect();
        let point = fields[0];
        let mode = ContextMode::parse(fields[1]).unwrap();
        assert_eq!(
            fields[2].parse::<usize>().unwrap(),
            report.points[point][&mode].calls
        );
        assert!(order[point] >= previous);
        previous = order[point];
        rows += 1;
    }
    assert_eq!(rows, report.points.values().map(|m| m.len()).sum::<usize>());
    assert!(rows > 0);
    assert!(ContextMode::parse("invalid").is_none());
}

#[test]
fn freeze_date_is_the_current_utc_calendar_date() {
    use tamma_jev_eval::thresholds;
    let before = time::OffsetDateTime::now_utc().date().to_string();
    let day = thresholds::today();
    let after = time::OffsetDateTime::now_utc().date().to_string();
    assert!(day == before || day == after);
}
