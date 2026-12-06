use super::format_timestamp;
use time::OffsetDateTime;

#[test]
fn event_timestamps_truncate_to_milliseconds_and_preserve_pre_calendar_instants() {
    let time = OffsetDateTime::UNIX_EPOCH
        .replace_nanosecond(123_999_999)
        .unwrap();
    assert_eq!(format_timestamp(time), "1970-01-01T00:00:00.123Z");
    let older = time.replace_year(-1).unwrap();
    assert_eq!(format_timestamp(older), older.unix_timestamp().to_string());
}
