//! A client decodes the JSON-RPC number after the store translates a failure.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use tamma_core::{CoreError, ErrorCode, Seq};
use tamma_store::StoreError;

#[test]
fn core_validation_errors_keep_their_protocol_meaning_through_the_store() {
    use CoreError::*;
    let json_error = serde_json::from_str::<bool>("?").unwrap_err();
    for error in [
        InvalidEventType("sample".into()),
        InvalidTag("sample".into()),
        InvalidSeq("sample".into()),
        InvalidCommandId("sample".into()),
        InvalidPrincipal("sample".into()),
        PayloadTooLarge { size: 2, limit: 1 },
        InvalidEvent("sample".into()),
        ProtocolMismatch {
            client: 2,
            server: 1,
        },
        StateRoot("sample".into()),
        Io(std::io::ErrorKind::NotFound.into()),
        Json(json_error),
    ] {
        let expected = match error {
            InvalidEventType(_)
            | InvalidTag(_)
            | InvalidSeq(_)
            | InvalidCommandId(_)
            | InvalidPrincipal(_)
            | PayloadTooLarge { .. }
            | InvalidEvent(_)
            | Json(_) => ErrorCode::InvalidParams,
            Io(_) | StateRoot(_) => ErrorCode::Internal,
            ProtocolMismatch { .. } => ErrorCode::ProtocolMismatch,
        };
        let number = StoreError::from(error).code().code();
        assert_eq!(ErrorCode::from_code(number), Some(expected));
    }
}

#[test]
fn store_failures_are_decodable_by_protocol_clients() {
    use StoreError::*;
    let json_error = serde_json::from_str::<bool>("?").unwrap_err();
    let invalid = CoreError::InvalidSeq("sample".into());
    for error in [
        Sqlite(rusqlite::Error::QueryReturnedNoRows),
        Core(invalid),
        Io(std::io::ErrorKind::NotFound.into()),
        Json(json_error),
        Overloaded,
        Closed,
        CommandIdReuse {
            command_id: "sample".into(),
        },
        UnsupportedSchema {
            event_type: "THREAD.START.COMPLETED".into(),
            version: 2,
        },
        Reducer {
            event_type: "THREAD.START.COMPLETED".into(),
            seq: Seq::ZERO,
            reason: "sample".into(),
        },
        Invalid("sample".into()),
        BlobTooLarge { size: 2, limit: 1 },
        BlobUnavailable {
            digest: "sample".into(),
            state: "evicted",
        },
        BlobCorrupt {
            digest: "sample".into(),
        },
        Corrupt("sample".into()),
    ] {
        let expected = match &error {
            Sqlite(_) | Io(_) | Json(_) | Corrupt(_) | BlobCorrupt { .. } => ErrorCode::Internal,
            Core(_)
            | Reducer { .. }
            | Invalid(_)
            | BlobTooLarge { .. }
            | BlobUnavailable { .. } => ErrorCode::InvalidParams,
            Overloaded => ErrorCode::Overloaded,
            Closed => ErrorCode::ShuttingDown,
            CommandIdReuse { .. } => ErrorCode::CommandIdReuse,
            UnsupportedSchema { .. } => ErrorCode::UnsupportedSchema,
        };
        assert_eq!(ErrorCode::from_code(error.code().code()), Some(expected));
    }
}
