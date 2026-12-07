use super::SubmitCodeParams;

#[test]
fn sign_in_diagnostics_identify_the_login_without_echoing_the_code() {
    let parsed: SubmitCodeParams = serde_json::from_value(serde_json::json!({
        "login_id":"fixture-login","code":"fixture-input"
    }))
    .unwrap();
    let diagnostic = format!("{parsed:?}");
    assert!(diagnostic.contains("fixture-login"));
    assert!(!diagnostic.contains(&parsed.code));
}
