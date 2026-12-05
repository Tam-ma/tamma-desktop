use super::*;
#[test]
fn unreadable_metadata_is_refused_without_disclosing_the_key_path() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let e = read_key_file_with_metadata(file.path(), |_| {
        Err(std::io::ErrorKind::PermissionDenied.into())
    })
    .unwrap_err();
    assert_eq!(e, "--key-file refused: it cannot be read");
}
