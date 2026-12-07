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
fn distinct_long_response_ids_retain_both_calls() {
    let prefix = "r".repeat(128);
    let rows = read_rows([
        usage(1016, 2, 0, 0, 0, &format!("{prefix}1")),
        usage(1016, 3, 0, 0, 0, &format!("{prefix}2")),
    ]);
    assert_eq!(rows.iter().map(|call| call.input).sum::<u64>(), 5);
}

#[test]
fn unrecognized_models_keep_their_display_name_and_skip_unknown_fixed_fields() {
    use super::fixture::{generation, usage, SCHEMA};
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("fixture.db");
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let mut row = generation(
        9001,
        "Experimental Model",
        1000,
        usage(9001, 7, 4, 0, 0, "one"),
    );
    // Valid extension fields of both fixed-width types.
    row.extend([0x09, 0, 0, 0, 0, 0, 0, 0, 0, 0x15, 0, 0, 0, 0]);
    db.execute("INSERT INTO gen_metadata(idx,data) VALUES (1,?1)", [row])
        .unwrap();
    for (idx, incomplete) in [
        (2, vec![0x09u8, 0]),
        (3, vec![0x15, 0]),
        (4, vec![0x00]),
        (5, vec![0xff; 10]),
        (6, vec![0x0b]),
        (7, vec![0x08]),    // Varint tag with no value.
        (8, vec![0x0a]),    // String tag with no length.
        (9, vec![0x10, 1]), // Envelope without a generation.
    ] {
        db.execute(
            "INSERT INTO gen_metadata(idx,data) VALUES (?1,?2)",
            rusqlite::params![idx, incomplete],
        )
        .unwrap();
    }
    let calls = super::conversation_calls(&file).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].model.as_deref(), Some("experimental-model"));
    assert_eq!((calls[0].input, calls[0].output), (7, 4));
}

#[test]
fn a_steps_only_database_stops_at_the_call_limit_even_in_the_middle_of_a_retry_list() {
    use super::{read_database_inner, MAX_CALLS, MAX_RETRIES};

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("limited.db");
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch("CREATE TABLE steps (metadata BLOB)")
        .unwrap();
    let mut row = Enc::default().msg(9, usage(1016, 1, 0, 0, 0, ""));
    let retry = Enc::default().msg(2, usage(1016, 2, 0, 0, 0, ""));
    for _ in 0..MAX_RETRIES {
        row = row.msg(28, retry.clone());
    }
    let calls_per_row = 1 + MAX_RETRIES;
    let last_row = MAX_CALLS.div_ceil(calls_per_row);
    db.execute(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?1)
         INSERT INTO steps(metadata) SELECT ?2 FROM n",
        rusqlite::params![last_row + 1, row.0],
    )
    .unwrap();
    let data = read_database_inner(&file, "sample").unwrap().unwrap();
    assert_eq!(data.candidates.len(), MAX_CALLS);
    let first = data.candidates.first().unwrap();
    assert_eq!((&*first.fallback_id, first.input), ("sample:step:1:p", 1));
    let last = data.candidates.last().unwrap();
    let slot = (MAX_CALLS - 1) % calls_per_row;
    let (name, tokens) = match slot {
        0 => ("p".to_owned(), 1),
        n => (format!("r{}", n - 1), 2),
    };
    assert_eq!(last.fallback_id, format!("sample:step:{last_row}:{name}"));
    assert_eq!(last.input, tokens);
}

#[test]
fn alias_rows_supply_missing_model_ids_without_borrowing_a_different_models_label() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("labels.db");
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let rows = [
        generation(0, "", 100, usage(0, 1, 0, 0, 0, "joined")),
        generation(9001, "Other", 101, usage(1016, 2, 0, 0, 0, "joined")),
        generation(9002, "Gemini 2.5 Pro", 102, usage(9002, 1, 0, 0, 0, "pro")),
        generation(
            9002,
            "Gemini 2.5 Flash",
            103,
            usage(9002, 1, 0, 0, 0, "flash"),
        ),
        generation(9002, "", 104, usage(9002, 1, 0, 0, 0, "unnamed")),
    ];
    for (idx, row) in rows.into_iter().enumerate() {
        db.execute(
            "INSERT INTO gen_metadata(idx,data) VALUES (?1,?2)",
            rusqlite::params![idx, row],
        )
        .unwrap();
    }
    let calls = conversation_calls(&file).unwrap();
    let model = |id: &str| {
        calls
            .iter()
            .find(|c| c.ids.iter().any(|key| key == id))
            .unwrap()
            .model
            .as_deref()
    };
    assert_eq!(calls.len(), 4);
    assert_eq!(model("joined"), Some("gemini-3.1-pro"));
    assert_eq!(model("pro"), Some("gemini-2.5-pro"));
    assert_eq!(model("flash"), Some("gemini-2.5-flash"));
    assert_eq!(model("unnamed"), None);
}

#[test]
fn a_missing_database_cannot_be_created_by_the_reader() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gone.db");
    let error = super::read_database_inner(&path, "gone").unwrap_err();
    assert!(matches!(
        super::read_error(&error),
        super::Read::NotConversation
    ));
    assert_eq!(
        conversation_calls(&path),
        Err(super::Unread::NotConversation)
    );
    assert!(!path.exists());
}
