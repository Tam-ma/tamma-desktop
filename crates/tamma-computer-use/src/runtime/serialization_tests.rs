use super::*;
#[test]
fn an_unrepresentable_map_key_becomes_an_internal_ipc_error() {
    let value = std::collections::BTreeMap::from([((1, 2), "fixture")]);
    let error = to_value(value).unwrap_err();
    assert_eq!(error.kind, crate::ErrorKind::Internal);
    assert_eq!(error.message, "encode failed");
}
