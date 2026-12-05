use super::fixture::{generation, usage, Enc, SCHEMA};
use super::{conversation_calls, Call};

fn read_rows(rows: impl IntoIterator<Item = Enc>) -> Vec<Call> {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.db");
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    for (idx, row) in rows.into_iter().enumerate() {
        db.execute(
            "INSERT INTO gen_metadata(idx,data) VALUES (?1,?2)",
            rusqlite::params![idx, generation(1016, "Gemini 3.1 Pro", 1000, row)],
        )
        .unwrap();
    }
    conversation_calls(&file).unwrap()
}

#[test]
fn every_response_id_field_recognizes_the_same_call() {
    for first in [7, 11, 12] {
        for second in [7, 11, 12] {
            let rows = read_rows([
                usage(1016, 7, 0, 3, 0, "").text(first, "joined"),
                usage(1016, 0, 5, 0, 2, "")
                    .text(second, "joined")
                    .uint(4, 13),
                usage(1016, 1, 0, 0, 0, "separate"),
            ]);
            assert_eq!(rows.len(), 2, "{first} then {second}");
            let merged = rows
                .iter()
                .find(|r| r.ids.iter().any(|id| id == "joined"))
                .unwrap();
            assert_eq!(
                (
                    merged.input,
                    merged.output,
                    merged.reasoning,
                    merged.cache_read,
                    merged.cache_write
                ),
                (7, 3, 2, 3, 13)
            );
        }
    }
}

#[test]
#[ignore = "BUG: a later row joining two known response ids leaves the call counted twice"]
fn later_alias_evidence_unifies_existing_calls() {
    let rows = read_rows([
        usage(1016, 7, 0, 0, 0, "first"),
        usage(1016, 0, 3, 0, 0, "second"),
        usage(1016, 7, 3, 0, 0, "first").text(12, "second"),
    ]);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].input, rows[0].output), (7, 3));
}

#[test]
#[ignore = "BUG: truncating distinct response ids to a common prefix loses usage"]
fn distinct_long_response_ids_retain_both_calls() {
    let prefix = "r".repeat(128);
    let rows = read_rows([
        usage(1016, 2, 0, 0, 0, &format!("{prefix}1")),
        usage(1016, 3, 0, 0, 0, &format!("{prefix}2")),
    ]);
    assert_eq!(rows.iter().map(|call| call.input).sum::<u64>(), 5);
}
